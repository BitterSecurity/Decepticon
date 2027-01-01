package engagement

import (
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestTranscriptIdentity(t *testing.T) {
	for _, tc := range []struct {
		name   string
		fields string
		reject bool
	}{
		{"legacy", "", false},
		{"empty", `"checkpoint":null,`, false},
		{"matching", `"checkpoint":{"thread_id":"saved"},`, false},
		{"foreign", `"checkpoint":{"thread_id":"other"},`, true},
		{"parent", `"checkpoint":{"thread_id":"saved"},"parent_checkpoint":{"thread_id":"other"},`, true},
		{"missing", `"checkpoint":{"checkpoint_id":"unbound"},`, true},
		{"blank", `"checkpoint":{"thread_id":""},`, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				fmt.Fprintf(w, `{%s"values":{"messages":[{"type":"human","content":"비공개 🔒"}]}}`, tc.fields)
			}))
			defer server.Close()
			state, err := FetchThreadState(t.Context(), server.Client(), server.URL, "saved")
			if tc.reject {
				if err == nil || err.Error() != "thread state identity mismatch" || state != nil {
					t.Fatal("expected a generic error and no transcript")
				}
			} else if err != nil || state == nil || len(state.Messages) != 1 || state.Messages[0].Content != "비공개 🔒" {
				t.Fatal("expected the saved transcript")
			}
		})
	}
}

func TestTranscriptReadContract(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		want       []string
	}{
		{"missing", "{}", nil},
		{"null", "null", nil},
		{"no values", `{"values":null}`, nil},
		{"invalid message", `{"values":{"messages":[null]}}`, nil},
		{"wrong shape", `{"values":[]}`, nil},
		{"empty", `{"values":{}}`, []string{}},
		{"mixed", `{"values":{"messages":[{"type":"human","content":"첫째 📚"},{"type":"ai","content":"private","additional_kwargs":{"decepticon_internal":true}},{"type":"ai","content":"둘째"},{"type":"human","content":"첫째 📚"}]}}`, []string{"첫째 📚", "둘째", "첫째 📚"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { io.WriteString(w, tc.body) }))
			defer server.Close()
			state, err := FetchThreadState(t.Context(), server.Client(), server.URL, "saved")
			if tc.want == nil {
				if err == nil || state != nil {
					t.Fatal("expected invalid state to be rejected")
				}
				return
			}
			if err != nil || state == nil || len(state.Messages) != len(tc.want) {
				t.Fatal("unexpected visible message count")
			}
			for i, text := range tc.want {
				if state.Messages[i].Content != text {
					t.Fatalf("message order mismatch at %d", i)
				}
			}
		})
	}
}

func TestTranscriptRefusesOversizedReplyWithValidPrefix(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		const prefix = `{"values":{}}`
		io.WriteString(w, prefix)
		padding := strings.Repeat(" ", 32<<10)
		for n := 0; n < 1024; n++ {
			io.WriteString(w, padding)
		}
	}))
	defer server.Close()
	state, err := FetchThreadState(t.Context(), server.Client(), server.URL, "saved")
	if err == nil || state != nil {
		t.Fatal("accepted a truncated response")
	}
}

func TestNameLookupRequiresCompleteRunReply(t *testing.T) {
	const id = "01a16679-e6af-4d09-a238-57ae6af4e79c"
	for _, tc := range []struct {
		name   string
		status int
		body   string
		allow  bool
	}{
		{"forbidden", 403, "private-marker", false},
		{"unauthorized", 401, "private-marker", false},
		{"unavailable", 503, "private-marker", false},
		{"truncated", 200, "[", false},
		{"trailing", 200, `[{"run_id":"r"}] {}`, false},
		{"oversize", 200, `[{"run_id":"r"}]` + strings.Repeat(" ", 4<<20), false},
		{"null", 200, "null", false},
		{"null item", 200, "[null]", false},
		{"missing run ID", 200, "[{}]", false},
		{"foreign", 200, `[{"run_id":"r","thread_id":"other"}]`, false},
		{"empty or filtered", 200, "[]", false},
		{"multiple", 200, `[{"run_id":"a"},{"run_id":"b"}]`, false},
		{"legacy", 200, `[{"run_id":"r"}]`, true},
		{"matching", 200, `[{"run_id":"r","thread_id":"` + id + `"}]`, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch r.URL.Path {
				case "/threads/search":
					fmt.Fprintf(w, `[{"thread_id":"%s"}]`, id)
				case "/threads/" + id + "/state":
					io.WriteString(w, `{"values":{"engagement_name":"saved"}}`)
				case "/threads/" + id + "/runs":
					w.WriteHeader(tc.status)
					io.WriteString(w, tc.body)
				default:
					t.Errorf("unexpected request %s", r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			got, err := ResolveThreadID(t.Context(), server.Client(), server.URL, "saved")
			if tc.allow {
				if err != nil || got != id {
					t.Fatalf("legacy lookup failed: %q, %v", got, err)
				}
			} else if got != "" || err == nil || strings.Contains(err.Error(), "private-marker") {
				t.Fatal("unverified name resolved or exposed server details")
			}
		})
	}
}

func TestExplicitHistoryIDWithoutRuns(t *testing.T) {
	const id = "01a16679-e6af-4d09-a238-57ae6af4e79c"
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet || r.URL.Path != "/threads/"+id+"/state" {
			t.Errorf("unexpected request: %s", r.URL.Path)
			http.NotFound(w, r)
			return
		}
		io.WriteString(w, `{"values":{}}`)
	}))
	defer server.Close()
	got, err := ResolveThreadID(t.Context(), server.Client(), server.URL, id)
	if err != nil || got != id {
		t.Fatalf("explicit lookup failed: %q, %v", got, err)
	}
}
