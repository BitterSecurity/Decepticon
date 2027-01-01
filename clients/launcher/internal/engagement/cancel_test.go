package engagement

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func newFakeLangGraph(t *testing.T, runs []map[string]any, cancelStatus int, cancelled *bool) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/threads/search" && r.Method == http.MethodPost:
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`[{"thread_id": "01a16679-e6af-4d09-a238-57ae6af4e79c"}]`))
		case r.URL.Path == "/threads/01a16679-e6af-4d09-a238-57ae6af4e79c/state" && r.Method == http.MethodGet:
			w.Header().Set("Content-Type", "application/json")
			// The state's engagement_name is deliberately WRONG here (a
			// shared plan document overwrote it, as happens under the
			// server workspace-mapping override) — resolution must win via
			// the run's input name.
			_, _ = w.Write([]byte(`{"values": {"engagement_name": "release-verify-1059", "messages": []}}`))
		case r.URL.Path == "/threads/01a16679-e6af-4d09-a238-57ae6af4e79c/runs" && r.Method == http.MethodGet:
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(runs)
		case r.URL.Path == "/threads/01a16679-e6af-4d09-a238-57ae6af4e79c/runs/run-active/cancel" && r.Method == http.MethodPost:
			*cancelled = true
			w.WriteHeader(cancelStatus)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	return server
}

func mustRuns(t *testing.T, body string) []map[string]any {
	t.Helper()
	var runs []map[string]any
	if err := json.Unmarshal([]byte(body), &runs); err != nil {
		t.Fatal(err)
	}
	return runs
}

func TestFindActiveRunPicksTheNewestCancellableRun(t *testing.T) {
	server := newFakeLangGraph(t, mustRuns(t, `[
		{"run_id": "run-done", "status": "success", "assistant_id": "a1", "kwargs": {"input": {"engagement_name": "cancel-verify"}}},
		{"run_id": "run-active", "status": "running", "assistant_id": "a2", "kwargs": {"input": {"engagement_name": "cancel-verify"}}},
		{"run_id": "run-pending", "status": "pending", "assistant_id": "a3", "kwargs": {"input": {"engagement_name": "cancel-verify"}}}
	]`), http.StatusNoContent, new(bool))

	run, err := FindActiveRun(context.Background(), server.Client(), server.URL,
		"01a16679-e6af-4d09-a238-57ae6af4e79c")
	if err != nil {
		t.Fatal(err)
	}
	// The API returns newest first; the finished run is skipped.
	if run == nil || run.RunID != "run-active" || run.Status != "running" {
		t.Fatalf("unexpected active run: %+v", run)
	}
}

func TestFindActiveRunReturnsNilWhenNothingRuns(t *testing.T) {
	server := newFakeLangGraph(t, mustRuns(t, `[
		{"run_id": "run-done", "status": "error", "assistant_id": "a1"}
	]`), http.StatusNoContent, new(bool))

	run, err := FindActiveRun(context.Background(), server.Client(), server.URL,
		"01a16679-e6af-4d09-a238-57ae6af4e79c")
	if err != nil {
		t.Fatal(err)
	}
	if run != nil {
		t.Fatalf("expected no active run, got %+v", run)
	}
}

func TestCancelRunAccepts204AndSurfacesErrors(t *testing.T) {
	cancelled := new(bool)
	server := newFakeLangGraph(t, nil, http.StatusNoContent, cancelled)

	if err := CancelRun(context.Background(), server.Client(), server.URL,
		"01a16679-e6af-4d09-a238-57ae6af4e79c", "run-active"); err != nil {
		t.Fatalf("204 cancel should succeed: %v", err)
	}
	if !*cancelled {
		t.Fatal("cancel endpoint was never called")
	}

	denied := newFakeLangGraph(t, nil, http.StatusForbidden, new(bool))
	err := CancelRun(context.Background(), denied.Client(), denied.URL,
		"01a16679-e6af-4d09-a238-57ae6af4e79c", "run-active")
	if err == nil || !strings.Contains(err.Error(), "403") {
		t.Fatalf("expected an HTTP 403 error, got %v", err)
	}
}

func TestCancelRunWaitsAndRejectsAccepted(t *testing.T) {
	var wait string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/threads/thread-1/runs/run-active/cancel" || r.Method != http.MethodPost {
			http.NotFound(w, r)
			return
		}
		wait = r.URL.Query().Get("wait")
		w.WriteHeader(http.StatusAccepted)
	}))
	t.Cleanup(server.Close)

	err := CancelRun(context.Background(), server.Client(), server.URL, "thread-1", "run-active")
	if wait != "1" {
		t.Fatalf("cancel must wait for termination, wait=%q", wait)
	}
	if err == nil || !strings.Contains(err.Error(), "unconfirmed") {
		t.Fatalf("HTTP 202 must stay unconfirmed, got %v", err)
	}
}

func TestCancelRunSucceedsAfterWaitOK(t *testing.T) {
	var wait string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/threads/thread-1/runs/run-active/cancel" || r.Method != http.MethodPost {
			http.NotFound(w, r)
			return
		}
		wait = r.URL.Query().Get("wait")
		w.WriteHeader(http.StatusOK)
	}))
	t.Cleanup(server.Close)

	if err := CancelRun(context.Background(), server.Client(), server.URL, "thread-1", "run-active"); err != nil {
		t.Fatalf("wait=1 HTTP 200 should confirm cancel: %v", err)
	}
	if wait != "1" {
		t.Fatalf("cancel must wait for termination, wait=%q", wait)
	}
}

func TestResolveThreadIDTrustsRunInputOverStateName(t *testing.T) {
	// Regression for the live-stack finding: under the server
	// workspace-mapping override a shared plan document reduces the
	// earlier engagement's name into a later engagement's thread state —
	// resolution must anchor on the run input instead.
	server := newFakeLangGraph(t, mustRuns(t, `[
		{"run_id": "run-active", "status": "running", "assistant_id": "a2", "kwargs": {"input": {"engagement_name": "cancel-verify"}}}
	]`), http.StatusNoContent, new(bool))

	threadID, err := ResolveThreadID(context.Background(), server.Client(), server.URL, "cancel-verify")
	if err != nil {
		t.Fatalf("resolution failed: %v", err)
	}
	if threadID != "01a16679-e6af-4d09-a238-57ae6af4e79c" {
		t.Fatalf("resolved to %q", threadID)
	}
	// The overwritten state name must NOT resolve.
	if _, err := ResolveThreadID(context.Background(), server.Client(), server.URL, "release-verify-1059"); err == nil {
		t.Fatal("the state-overwritten name must not resolve to this thread")
	}
}

func TestCancelRunDoesNotEchoServerBody(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "Authorization: Bearer synthetic-private-value\n\x1b[2J", http.StatusForbidden)
	}))
	defer server.Close()

	err := CancelRun(context.Background(), server.Client(), server.URL, "thread", "run")
	if err == nil || err.Error() != "run cancel returned HTTP 403" {
		t.Fatal("cancel failure should report only the HTTP status")
	}
}
func TestFindBusyThreadRequiresExplicitEmptyListForIdle(t *testing.T) {
	for _, reply := range []string{
		"null", "[{}]", "[null]", `[{"thread_id":""}]`, `[{"thread_id":"private-value"}]`,
		"[] []", "[] trailing", "[]" + strings.Repeat(" ", 8<<20),
	} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			_, _ = io.WriteString(w, reply)
		}))
		thread, err := FindBusyThread(context.Background(), server.Client(), server.URL)
		server.Close()
		if err == nil || thread != "" {
			t.Errorf("invalid busy response of length %d accepted", len(reply))
		}
		if err != nil && strings.Contains(err.Error(), "private-value") {
			t.Error("server data in error")
		}
	}
}
func TestFindBusyThreadReturnsTheBusyIDOrEmpty(t *testing.T) {
	busy := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/threads/search" || r.Method != http.MethodPost {
			http.NotFound(w, r)
			return
		}
		body, _ := io.ReadAll(r.Body)
		if !strings.Contains(string(body), `"busy"`) {
			http.Error(w, "expected a busy-status search", http.StatusBadRequest)
			return
		}
		_, _ = w.Write([]byte(`[{"thread_id":"01a16679-e6af-4d09-a238-57ae6af4e79c"}]`))
	}))
	t.Cleanup(busy.Close)
	thread, err := FindBusyThread(context.Background(), busy.Client(), busy.URL)
	if err != nil || thread != "01a16679-e6af-4d09-a238-57ae6af4e79c" {
		t.Fatalf("busy thread = %q, %v", thread, err)
	}

	idle := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`[]`))
	}))
	t.Cleanup(idle.Close)
	thread, err = FindBusyThread(context.Background(), idle.Client(), idle.URL)
	if err != nil || thread != "" {
		t.Fatalf("idle search = %q, %v", thread, err)
	}
}
