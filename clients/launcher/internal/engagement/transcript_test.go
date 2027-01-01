package engagement

import (
	"fmt"
	"net/http"
	"net/http/httptest"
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
