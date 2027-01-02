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
		{"matching revision", `"checkpoint_id":"c","checkpoint":{"thread_id":"saved","checkpoint_id":"c"},`, false},
		{"nested only", `"checkpoint":{"thread_id":"saved","checkpoint_id":"c"},`, false},
		{"flat only", `"checkpoint_id":"c",`, false},
		{"null revision", `"checkpoint_id":null,"checkpoint":null,`, false},
		{"revision conflict", `"checkpoint_id":"c","checkpoint":{"thread_id":"saved","checkpoint_id":"other"},`, true},
		{"parent conflict", `"parent_checkpoint_id":"p","parent_checkpoint":{"thread_id":"saved","checkpoint_id":"other"},`, true},
		{"blank revision", `"checkpoint_id":" ",`, true},
		{"blank nested revision", `"parent_checkpoint":{"thread_id":"saved","checkpoint_id":""},`, true},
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

func TestNameLookupDistinguishesIncompleteSearch(t *testing.T) {
	for _, tc := range []struct {
		name, state, runs, next, total string
		want                           string
	}{
		{name: "forbidden state", state: "denied", want: "incomplete"},
		{name: "broken state", state: "{", want: "incomplete"},
		{name: "broken run", runs: "[", want: "incomplete"},
		{name: "filtered run", runs: "[]", want: "incomplete"},
		{name: "more pages", next: "1", total: "2", want: "incomplete"},
		{name: "missing row", total: "2", want: "incomplete"},
		{name: "bad count", total: "private-marker", want: "incomplete"},
		{name: "complete", total: "1", want: "no thread found"},
		{name: "legacy", want: "no thread found"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch r.URL.Path {
				case "/threads/search":
					if tc.next != "" {
						w.Header().Set("X-Pagination-Next", tc.next)
					}
					if tc.total != "" {
						w.Header().Set("X-Pagination-Total", tc.total)
					}
					io.WriteString(w, `[{"thread_id":"private-marker"}]`)
				case "/threads/private-marker/state":
					switch tc.state {
					case "denied":
						http.Error(w, "private-marker", http.StatusForbidden)
					case "":
						io.WriteString(w, `{"values":{"engagement_name":"other"}}`)
					default:
						io.WriteString(w, tc.state)
					}
				case "/threads/private-marker/runs":
					if tc.runs != "" {
						io.WriteString(w, tc.runs)
						return
					}
					io.WriteString(w, `[{"run_id":"r"}]`)
				default:
					t.Errorf("unexpected request %s", r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			got, err := ResolveThreadID(t.Context(), server.Client(), server.URL, "saved")
			if got != "" || err == nil || !strings.Contains(err.Error(), tc.want) || strings.Contains(err.Error(), "private-marker") {
				t.Fatalf("expected %q without server details, got %q, %v", tc.want, got, err)
			}
		})
	}
}

func TestEmptyPageWithMoreResultsCannotConfirmIdle(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Pagination-Total", "1")
		io.WriteString(w, "[]")
	}))
	defer server.Close()
	if id, err := FindBusyThread(t.Context(), server.Client(), server.URL); err == nil || id != "" {
		t.Fatal("accepted contradictory empty page as idle")
	}
}

func TestThreadPageRequiresEvidenceAtLimit(t *testing.T) {
	for _, tc := range []struct {
		total    string
		complete bool
	}{
		{"", false},
		{"2", true},
		{"3", false},
	} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if tc.total != "" {
				w.Header().Set("X-Pagination-Total", tc.total)
			}
			io.WriteString(w, `[{"thread_id":"first"},{"thread_id":"second"}]`)
		}))
		page, err := searchThreadIDs(t.Context(), server.Client(), server.URL, threadQuery{Limit: 2})
		server.Close()
		if err != nil || page.complete != tc.complete || len(page.ids) != 2 {
			t.Fatalf("unexpected result at limit with total %q: %v, %v", tc.total, page, err)
		}
	}
}

func TestThreadPageRejectsDuplicateAndExcessRows(t *testing.T) {
	for _, body := range []string{
		`[{"thread_id":"a"},{"thread_id":"a"}]`,
		`[{"thread_id":"a"},{"thread_id":"b"},{"thread_id":"c"}]`,
	} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			io.WriteString(w, body)
		}))
		page, err := searchThreadIDs(t.Context(), server.Client(), server.URL, threadQuery{Limit: 2})
		server.Close()
		if err == nil || len(page.ids) != 0 {
			t.Fatal("returned invalid thread page")
		}
	}
}
