package health

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

const (
	DefaultSkillogyPort = "9100"
	maxProtocolBytes    = 64 << 10
	quantumRuntimeName  = "quantum-rust"
	quantumSchema       = 1
)

var neo4jDatabaseName = regexp.MustCompile(`^[A-Za-z0-9._-]+$`)

// ProbeResult is one read-only host diagnostic.
type ProbeResult struct {
	OK     bool   `json:"ok"`
	Detail string `json:"detail"`
}

// RuntimeReport separates Quantum process identity from KG reachability.
type RuntimeReport struct {
	OK      bool        `json:"ok"`
	Quantum ProbeResult `json:"quantum"`
	KG      ProbeResult `json:"kg"`
}

func DiagnoseQuantumAndKG(ctx context.Context, env map[string]string) RuntimeReport {
	quantum := probeQuantum(ctx, env)
	kg := ProbeKG(ctx, env)
	return RuntimeReport{
		OK:      quantum.OK && kg.OK,
		Quantum: quantum,
		KG:      kg,
	}
}

func probeQuantum(ctx context.Context, env map[string]string) ProbeResult {
	if err := ProbeLangGraph(ctx, env); err != nil {
		return ProbeResult{Detail: err.Error()}
	}
	if err := ProbeQuantumProtocol(ctx, env); err != nil {
		return ProbeResult{Detail: err.Error()}
	}
	return ProbeResult{OK: true, Detail: "Quantum runtime quantum-rust schemaVersion 1 and decepticon assistant ready"}
}

// ProbeQuantumProtocol requires the live operator protocol identity.
func ProbeQuantumProtocol(ctx context.Context, env map[string]string) error {
	port, err := publishedPort(env, "LANGGRAPH_PORT", DefaultLangGraphPort)
	if err != nil {
		return err
	}
	endpoint := "http://127.0.0.1:" + strconv.Itoa(port) + "/_decepticon/local/protocol"
	body, status, err := hostGETWithToken(ctx, endpoint, quantumAPIToken(env))
	if err != nil {
		return fmt.Errorf("Quantum protocol request failed (%s): %w", endpoint, err)
	}
	if status != http.StatusOK {
		return fmt.Errorf("Quantum protocol returned HTTP %d (%s)", status, endpoint)
	}
	var protocol struct {
		SchemaVersion int    `json:"schemaVersion"`
		Runtime       string `json:"runtime"`
	}
	if err := json.Unmarshal(body, &protocol); err != nil {
		return fmt.Errorf("Quantum protocol JSON is invalid (%s): %w", endpoint, err)
	}
	if protocol.SchemaVersion != quantumSchema || protocol.Runtime != quantumRuntimeName {
		return fmt.Errorf("Quantum protocol identity mismatch at %s: schemaVersion=%d runtime=%q", endpoint, protocol.SchemaVersion, protocol.Runtime)
	}
	return nil
}

// ProbeKG checks published Neo4j HTTP liveness and, when credentials exist,
// one authenticated read-only query. It does not reuse CheckNeo4j.
func ProbeKG(ctx context.Context, env map[string]string) ProbeResult {
	port, err := publishedPort(env, "NEO4J_HTTP_PORT", DefaultNeo4jHTTPPort)
	if err != nil {
		return ProbeResult{Detail: err.Error()}
	}
	base := "http://127.0.0.1:" + strconv.Itoa(port)
	_, status, err := hostGET(ctx, base+"/")
	if err != nil {
		return ProbeResult{Detail: fmt.Sprintf("Neo4j HTTP request failed (%s): %v", base, err)}
	}
	if status < 200 || status > 299 {
		return ProbeResult{Detail: fmt.Sprintf("Neo4j HTTP returned %d (%s)", status, base)}
	}
	password := neo4jPassword(env)
	if password == "" {
		return ProbeResult{OK: true, Detail: fmt.Sprintf("Neo4j HTTP reachable at %s; authenticated query skipped because no Neo4j password is configured", base)}
	}
	if err := probeNeo4jQuery(ctx, env, base, password); err != nil {
		return ProbeResult{Detail: err.Error()}
	}
	return ProbeResult{OK: true, Detail: fmt.Sprintf("Neo4j HTTP reachable at %s and authenticated RETURN 1 succeeded", base)}
}

func probeNeo4jQuery(ctx context.Context, env map[string]string, base, password string) error {
	database := config.Get(env, "DECEPTICON_NEO4J_DATABASE", "neo4j")
	if !neo4jDatabaseName.MatchString(database) {
		return fmt.Errorf("invalid Neo4j database name %q", database)
	}
	user := config.Get(env, "DECEPTICON_NEO4J_USER", "neo4j")
	endpoint := base + "/db/" + database + "/tx/commit"
	payload := []byte(`{"statements":[{"statement":"RETURN 1 AS ok"}]}`)
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(payload))
	if err != nil {
		return fmt.Errorf("Neo4j query endpoint invalid (%s): %w", endpoint, err)
	}
	request.Header.Set("Content-Type", "application/json")
	request.Header.Set("Accept", "application/json")
	request.Header.Set("Authorization", "Basic "+base64.StdEncoding.EncodeToString([]byte(user+":"+password)))
	response, err := diagnosticClient().Do(request)
	if err != nil {
		return fmt.Errorf("Neo4j authenticated query failed (%s): %w", endpoint, err)
	}
	defer response.Body.Close()
	body, readErr := io.ReadAll(io.LimitReader(response.Body, maxProtocolBytes+1))
	if readErr != nil {
		return fmt.Errorf("Neo4j authenticated query read failed (%s): %w", endpoint, readErr)
	}
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("Neo4j authenticated query returned HTTP %d (%s)", response.StatusCode, endpoint)
	}
	var parsed struct {
		Errors []struct {
			Message string `json:"message"`
		} `json:"errors"`
	}
	if err := json.Unmarshal(body, &parsed); err != nil {
		return fmt.Errorf("Neo4j authenticated query JSON is invalid (%s): %w", endpoint, err)
	}
	if len(parsed.Errors) > 0 {
		return fmt.Errorf("Neo4j authenticated query returned errors (%s)", endpoint)
	}
	return nil
}

// ProbeSkillogy checks the published Skillogy REST health route.
func ProbeSkillogy(ctx context.Context, env map[string]string) ProbeResult {
	if skillogyDisabled(env) {
		return ProbeResult{OK: true, Detail: "Skillogy disabled; filesystem fallback is active"}
	}
	port, err := publishedPort(env, "SKILLOGY_REST_PORT", DefaultSkillogyPort)
	if err != nil {
		return ProbeResult{Detail: err.Error()}
	}
	endpoint := "http://127.0.0.1:" + strconv.Itoa(port) + "/v1/health"
	_, status, err := hostGET(ctx, endpoint)
	if err != nil {
		return ProbeResult{Detail: fmt.Sprintf("Skillogy request failed (%s): %v", endpoint, err)}
	}
	if status < 200 || status > 299 {
		return ProbeResult{Detail: fmt.Sprintf("Skillogy returned HTTP %d (%s)", status, endpoint)}
	}
	return ProbeResult{OK: true, Detail: fmt.Sprintf("Skillogy healthy at %s", endpoint)}
}

// ProbeHostSandbox runs only when SANDBOX_URL points at a loopback host.
func ProbeHostSandbox(ctx context.Context, env map[string]string) (ProbeResult, bool) {
	raw := strings.TrimSpace(config.Get(env, "SANDBOX_URL", ""))
	if process, set := os.LookupEnv("SANDBOX_URL"); set {
		raw = strings.TrimSpace(process)
	}
	if raw == "" {
		return ProbeResult{}, false
	}
	if !strings.HasPrefix(raw, "http://127.0.0.1:") && !strings.HasPrefix(raw, "http://localhost:") {
		return ProbeResult{}, false
	}
	endpoint := strings.TrimRight(raw, "/") + "/healthz"
	_, status, err := hostGET(ctx, endpoint)
	if err != nil {
		return ProbeResult{Detail: fmt.Sprintf("sandbox request failed (%s): %v", endpoint, err)}, true
	}
	if status < 200 || status > 299 {
		return ProbeResult{Detail: fmt.Sprintf("sandbox returned HTTP %d (%s)", status, endpoint)}, true
	}
	return ProbeResult{OK: true, Detail: fmt.Sprintf("sandbox healthy at %s", endpoint)}, true
}

func publishedPort(env map[string]string, key, fallback string) (int, error) {
	port := config.Get(env, key, fallback)
	if processPort, set := os.LookupEnv(key); set {
		port = processPort
		if port == "" {
			port = fallback
		}
	}
	portNumber, err := strconv.Atoi(port)
	if err != nil || portNumber < 1 || portNumber > 65535 {
		return 0, fmt.Errorf("invalid %s %q: expected an integer from 1 to 65535", key, port)
	}
	return portNumber, nil
}

func hostGET(ctx context.Context, endpoint string) ([]byte, int, error) {
	return hostGETWithToken(ctx, endpoint, "")
}

func hostGETWithToken(ctx context.Context, endpoint, token string) ([]byte, int, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return nil, 0, err
	}
	if token != "" {
		request.Header.Set("x-api-key", token)
	}
	response, err := diagnosticClient().Do(request)
	if err != nil {
		return nil, 0, err
	}
	defer response.Body.Close()
	body, readErr := io.ReadAll(io.LimitReader(response.Body, maxProtocolBytes+1))
	if readErr != nil {
		return nil, response.StatusCode, readErr
	}
	if len(body) > maxProtocolBytes {
		return nil, response.StatusCode, fmt.Errorf("response exceeds %d bytes", maxProtocolBytes)
	}
	return body, response.StatusCode, nil
}

func diagnosticClient() *http.Client {
	return &http.Client{
		Timeout: 5 * time.Second,
		CheckRedirect: func(_ *http.Request, _ []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
}

func neo4jPassword(env map[string]string) string {
	if process, set := os.LookupEnv("NEO4J_PASSWORD"); set {
		return process
	}
	if password := strings.TrimSpace(config.Get(env, "NEO4J_PASSWORD", "")); password != "" {
		return password
	}
	return strings.TrimSpace(config.Get(env, "DECEPTICON_NEO4J_PASSWORD", ""))
}

func skillogyDisabled(env map[string]string) bool {
	value, present := env["DECEPTICON_USE_SKILLOGY"]
	if process, set := os.LookupEnv("DECEPTICON_USE_SKILLOGY"); set {
		value = process
		present = true
	}
	if !present {
		return false
	}
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "", "0", "false", "no", "off":
		return true
	default:
		return false
	}
}
