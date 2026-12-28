package engagement

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"
)

func TestApplyAPITokenReadsPersistedInstallationOnNewProcess(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "placeholder")
	if err := os.Unsetenv("DECEPTICON_QUANTUM_API_TOKEN"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, ".env"), []byte("DECEPTICON_QUANTUM_API_TOKEN=synthetic-persisted\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	req, err := http.NewRequest(http.MethodGet, "http://127.0.0.1:2024/threads", nil)
	if err != nil {
		t.Fatal(err)
	}
	ApplyAPIToken(req)
	if got := req.Header.Get("x-api-key"); got != "synthetic-persisted" {
		t.Fatalf("new process token = %q, want persisted installation token", got)
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("x-api-key") != "synthetic-persisted" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		if r.Method == http.MethodGet {
			_, _ = w.Write([]byte(`[{"run_id":"run-1","status":"running","assistant_id":"decepticon"}]`))
			return
		}
		w.WriteHeader(http.StatusNoContent)
	}))
	defer server.Close()
	run, err := FindActiveRun(context.Background(), DefaultLogsClient(), server.URL, "thread-1")
	if err != nil || run == nil || run.RunID != "run-1" {
		t.Fatalf("new process could not read run with persisted token: %v, %+v", err, run)
	}
	if err := CancelRun(context.Background(), DefaultLogsClient(), server.URL, "thread-1", run.RunID); err != nil {
		t.Fatalf("new process could not cancel with persisted token: %v", err)
	}
}

func TestApplyAPITokenOnlyToLocalQuantumOrigin(t *testing.T) {
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-token")
	for _, tc := range []struct {
		url  string
		want string
	}{
		{"http://127.0.0.1:2024/threads", "synthetic-token"},
		{"http://[::1]:2024/threads", "synthetic-token"},
		{"http://localhost:2024/threads", "synthetic-token"},
		{"https://remote.example/threads", ""},
		{"http://localhost.example/threads", ""},
	} {
		req, err := http.NewRequest(http.MethodGet, tc.url, nil)
		if err != nil {
			t.Fatal(err)
		}
		ApplyAPIToken(req)
		if got := req.Header.Get("x-api-key"); got != tc.want {
			t.Errorf("%s: token = %q, want %q", tc.url, got, tc.want)
		}
	}
}

func TestDefaultLogsClientDoesNotForwardTokenOnRedirect(t *testing.T) {
	t.Setenv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-token")
	var redirected atomic.Bool
	sink := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		redirected.Store(true)
		w.WriteHeader(http.StatusOK)
	}))
	defer sink.Close()
	source := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Location", sink.URL)
		w.WriteHeader(http.StatusFound)
	}))
	defer source.Close()
	_, err := FindActiveRun(context.Background(), DefaultLogsClient(), source.URL, "synthetic-thread")
	if err == nil {
		t.Fatal("redirected API response was accepted")
	}
	if redirected.Load() {
		t.Fatal("authenticated request followed redirect")
	}
}
