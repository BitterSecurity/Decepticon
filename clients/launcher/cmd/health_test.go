package cmd

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestKGHealthReportsQuantumAndKGWithoutDocker(t *testing.T) {
	home := t.TempDir()
	quantum := quantumFixture(t, "quantum-rust")
	neo4j := neo4jFixture(t, "secret")
	writeHealthEnv(t, home, quantum, neo4j, "secret")
	t.Setenv("DECEPTICON_HOME", home)
	unsetHealthPorts(t)

	var stdout, stderr bytes.Buffer
	healthCmd.SetOut(&stdout)
	healthCmd.SetErr(&stderr)
	t.Cleanup(func() {
		healthCmd.SetOut(nil)
		healthCmd.SetErr(nil)
	})
	if err := healthCmd.RunE(healthCmd, nil); err != nil {
		t.Fatalf("kg-health failed: %v\nstdout=%s\nstderr=%s", err, stdout.String(), stderr.String())
	}
	var report struct {
		OK      bool `json:"ok"`
		Quantum struct {
			OK bool `json:"ok"`
		} `json:"quantum"`
		KG struct {
			OK bool `json:"ok"`
		} `json:"kg"`
	}
	if err := json.Unmarshal(stdout.Bytes(), &report); err != nil {
		t.Fatalf("kg-health did not print JSON on stdout: %v\nstdout=%s\nstderr=%s", err, stdout.String(), stderr.String())
	}
	if !report.OK || !report.Quantum.OK || !report.KG.OK {
		t.Fatalf("unexpected report: %+v", report)
	}

	alias, _, err := rootCmd.Find([]string{"graph-health"})
	if err != nil || alias != healthCmd {
		t.Fatalf("graph-health alias missing: %v", err)
	}
}

func TestKGHealthFailsWhenProtocolRuntimeIsWrong(t *testing.T) {
	home := t.TempDir()
	quantum := quantumFixture(t, "langgraph")
	neo4j := neo4jFixture(t, "secret")
	writeHealthEnv(t, home, quantum, neo4j, "secret")
	t.Setenv("DECEPTICON_HOME", home)
	unsetHealthPorts(t)

	var stdout bytes.Buffer
	healthCmd.SetOut(&stdout)
	t.Cleanup(func() { healthCmd.SetOut(nil) })
	err := healthCmd.RunE(healthCmd, nil)
	if err == nil {
		t.Fatal("wrong protocol runtime succeeded")
	}
	if !strings.Contains(stdout.String(), `"quantum"`) || !strings.Contains(stdout.String(), `"ok": false`) {
		t.Fatalf("report did not show Quantum failure on stdout:\n%s", stdout.String())
	}
}

func quantumFixture(t *testing.T, runtime string) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ok":
			w.WriteHeader(http.StatusOK)
		case "/assistants/search":
			_, _ = w.Write([]byte(`[{"graph_id":"decepticon"}]`))
		case "/_decepticon/local/protocol":
			_ = json.NewEncoder(w).Encode(map[string]any{"schemaVersion": 1, "runtime": runtime})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	return server
}

func neo4jFixture(t *testing.T, password string) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/":
			w.WriteHeader(http.StatusOK)
		case r.Method == http.MethodPost && strings.HasPrefix(r.URL.Path, "/db/") && strings.HasSuffix(r.URL.Path, "/tx/commit"):
			_, pass, ok := r.BasicAuth()
			if !ok || pass != password {
				w.WriteHeader(http.StatusUnauthorized)
				return
			}
			_, _ = w.Write([]byte(`{"results":[],"errors":[]}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	return server
}

func writeHealthEnv(t *testing.T, home string, quantum, neo4j *httptest.Server, password string) {
	t.Helper()
	body := "LANGGRAPH_PORT=" + strings.TrimPrefix(quantum.URL, "http://127.0.0.1:") + "\n" +
		"NEO4J_HTTP_PORT=" + strings.TrimPrefix(neo4j.URL, "http://127.0.0.1:") + "\n" +
		"NEO4J_PASSWORD=" + password + "\n"
	if err := os.WriteFile(filepath.Join(home, ".env"), []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
}

func unsetHealthPorts(t *testing.T) {
	t.Helper()
	for _, key := range []string{"LANGGRAPH_PORT", "NEO4J_HTTP_PORT", "NEO4J_PASSWORD", "SKILLOGY_REST_PORT", "DECEPTICON_USE_SKILLOGY", "SANDBOX_URL"} {
		previous, present := os.LookupEnv(key)
		if err := os.Unsetenv(key); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			if present {
				_ = os.Setenv(key, previous)
				return
			}
			_ = os.Unsetenv(key)
		})
	}
}
