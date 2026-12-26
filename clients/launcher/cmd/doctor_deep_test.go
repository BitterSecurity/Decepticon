package cmd

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestDoctorDeepUsesHostProbesAndKeepsOptionalFailures(t *testing.T) {
	home := t.TempDir()
	quantum := quantumFixture(t, "quantum-rust")
	neo4j := neo4jFixture(t, "secret")
	skillogy := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/health" {
			http.NotFound(w, r)
			return
		}
		w.WriteHeader(http.StatusOK)
	}))
	t.Cleanup(skillogy.Close)
	body := "LANGGRAPH_PORT=" + strings.TrimPrefix(quantum.URL, "http://127.0.0.1:") + "\n" +
		"NEO4J_HTTP_PORT=" + strings.TrimPrefix(neo4j.URL, "http://127.0.0.1:") + "\n" +
		"SKILLOGY_REST_PORT=" + strings.TrimPrefix(skillogy.URL, "http://127.0.0.1:") + "\n" +
		"NEO4J_PASSWORD=secret\n" +
		"DECEPTICON_USE_SKILLOGY=1\n"
	if err := os.WriteFile(filepath.Join(home, ".env"), []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	unsetHealthPorts(t)
	t.Setenv("SANDBOX_URL", "http://sandbox:9999")

	report := doctorReport{OK: true}
	addDeepRuntimeChecksForEngagement(context.Background(), &report, "example-engagement")
	if !report.OK {
		t.Fatalf("optional deep checks changed required OK: %+v", report)
	}
	got := map[string]doctorCheck{}
	for _, check := range report.Checks {
		got[check.Name] = check
		if check.Required {
			t.Fatalf("deep check %s became required", check.Name)
		}
	}
	for _, name := range []string{"runtime_quantum", "runtime_kg", "runtime_skillogy", "runtime_engagement"} {
		check, ok := got[name]
		if !ok || !check.OK {
			t.Fatalf("missing healthy deep check %s: %+v", name, report.Checks)
		}
	}
	if _, probed := got["runtime_sandbox"]; probed {
		t.Fatal("unpublished sandbox URL was probed from the host")
	}
	if !strings.Contains(got["runtime_engagement"].Detail, "unavailable") {
		t.Fatalf("engagement report claimed scoped counts: %s", got["runtime_engagement"].Detail)
	}

	skillogy.Close()
	failed := doctorReport{OK: true}
	addDeepRuntimeChecks(context.Background(), &failed)
	if !failed.OK {
		t.Fatal("optional Skillogy failure changed required OK")
	}
	var skillogyCheck doctorCheck
	for _, check := range failed.Checks {
		if check.Name == "runtime_skillogy" {
			skillogyCheck = check
		}
	}
	if skillogyCheck.OK {
		t.Fatalf("closed Skillogy still reported healthy: %+v", failed.Checks)
	}
}
