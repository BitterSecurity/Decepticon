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
