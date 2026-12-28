package health

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
)

func TestProbeQuantumProtocolRequiresSchemaAndRuntime(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/_decepticon/local/protocol" {
			http.NotFound(w, r)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"schemaVersion": 1, "runtime": "quantum-rust"})
	}))
	defer server.Close()
	port := strings.TrimPrefix(server.URL, "http://127.0.0.1:")
	t.Setenv("LANGGRAPH_PORT", port)
	if err := ProbeQuantumProtocol(context.Background(), map[string]string{"LANGGRAPH_PORT": "invalid"}); err != nil {
		t.Fatalf("valid protocol rejected: %v", err)
	}

	wrong := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"schemaVersion": 1, "runtime": "langgraph"})
	}))
	defer wrong.Close()
	t.Setenv("LANGGRAPH_PORT", strings.TrimPrefix(wrong.URL, "http://127.0.0.1:"))
	if err := ProbeQuantumProtocol(context.Background(), nil); err == nil || !strings.Contains(err.Error(), "identity mismatch") {
		t.Fatalf("wrong runtime accepted: %v", err)
	}
}

func TestProbeQuantumProtocolUsesInstallationToken(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-api-key") != "synthetic-token" {
			http.Error(w, "unauthorized", http.StatusUnauthorized)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"schemaVersion": 1, "runtime": "quantum-rust"})
	}))
	defer server.Close()
	port := strings.TrimPrefix(server.URL, "http://127.0.0.1:")
	t.Setenv("LANGGRAPH_PORT", port)
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-token")
	if err := ProbeQuantumProtocol(context.Background(), map[string]string{"DECEPTICON_QUANTUM_API_TOKEN": "wrong-saved-token"}); err != nil {
		t.Fatalf("authenticated Quantum protocol rejected: %v", err)
	}
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "")
	if err := ProbeQuantumProtocol(context.Background(), nil); err == nil || !strings.Contains(err.Error(), "401") {
		t.Fatalf("missing token did not fail: %v", err)
	}
}

func TestProbeKGRejectsUnauthorizedAndHonorsCredentials(t *testing.T) {
	var sawAuth bool
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/":
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte(`{"neo4j_version":"5"}`))
		case r.Method == http.MethodPost && r.URL.Path == "/db/neo4j/tx/commit":
			user, pass, ok := r.BasicAuth()
			if !ok || user != "neo4j" || pass != "secret" {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			sawAuth = true
			_, _ = w.Write([]byte(`{"results":[{"columns":["ok"],"data":[{"row":[1]}]}],"errors":[]}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer server.Close()
	port := strings.TrimPrefix(server.URL, "http://127.0.0.1:")
	t.Setenv("NEO4J_HTTP_PORT", port)
	t.Setenv("NEO4J_PASSWORD", "wrong")
	failed := ProbeKG(context.Background(), map[string]string{"NEO4J_HTTP_PORT": port, "NEO4J_PASSWORD": "wrong"})
	if failed.OK {
		t.Fatalf("wrong password reported healthy: %+v", failed)
	}

	t.Setenv("NEO4J_PASSWORD", "secret")
	ok := ProbeKG(context.Background(), map[string]string{"NEO4J_PASSWORD": "secret"})
	if !ok.OK || !sawAuth {
		t.Fatalf("authenticated query did not succeed: %+v sawAuth=%v", ok, sawAuth)
	}
}

func TestProbeKGTreatsUnauthorizedDiscoveryAsFailure(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusUnauthorized)
	}))
	defer server.Close()
	t.Setenv("NEO4J_HTTP_PORT", strings.TrimPrefix(server.URL, "http://127.0.0.1:"))
	result := ProbeKG(context.Background(), nil)
	if result.OK {
		t.Fatalf("HTTP 401 reported healthy: %+v", result)
	}
}

func TestProbeSkillogyUsesV1Health(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/health" {
			http.NotFound(w, r)
			return
		}
		w.WriteHeader(http.StatusOK)
	}))
	defer server.Close()
	t.Setenv("SKILLOGY_REST_PORT", strings.TrimPrefix(server.URL, "http://127.0.0.1:"))
	t.Setenv("DECEPTICON_USE_SKILLOGY", "1")
	result := ProbeSkillogy(context.Background(), nil)
	if !result.OK {
		t.Fatalf("Skillogy /v1/health failed: %+v", result)
	}
}

func TestDiagnoseQuantumAndKGSeparatesFailures(t *testing.T) {
	quantum := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ok":
			w.WriteHeader(http.StatusOK)
		case "/assistants/search":
			_, _ = w.Write([]byte(`[{"graph_id":"decepticon"}]`))
		case "/_decepticon/local/protocol":
			_ = json.NewEncoder(w).Encode(map[string]any{"schemaVersion": 1, "runtime": "quantum-rust"})
		default:
			http.NotFound(w, r)
		}
	}))
	defer quantum.Close()
	t.Setenv("LANGGRAPH_PORT", strings.TrimPrefix(quantum.URL, "http://127.0.0.1:"))
	t.Setenv("NEO4J_HTTP_PORT", "1")
	previous, present := os.LookupEnv("NEO4J_PASSWORD")
	_ = os.Unsetenv("NEO4J_PASSWORD")
	t.Cleanup(func() {
		if present {
			_ = os.Setenv("NEO4J_PASSWORD", previous)
			return
		}
		_ = os.Unsetenv("NEO4J_PASSWORD")
	})
	report := DiagnoseQuantumAndKG(context.Background(), nil)
	if !report.Quantum.OK || report.KG.OK || report.OK {
		t.Fatalf("expected Quantum up and KG down: %+v", report)
	}
}
