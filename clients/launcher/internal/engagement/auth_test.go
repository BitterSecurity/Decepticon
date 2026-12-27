package engagement

import (
	"context"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
)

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
