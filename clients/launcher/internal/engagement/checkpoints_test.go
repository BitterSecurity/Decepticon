package engagement

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
)

func TestSavedCheckpoints(t *testing.T) {
	data, err := os.ReadFile("../../../../contracts/history/checkpoints.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name   string
		Valid  *bool
		Fields map[string]json.RawMessage
	}
	if err := json.Unmarshal(data, &cases); err != nil || len(cases) == 0 {
		t.Fatalf("invalid checkpoint cases: %v", err)
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			if tc.Valid == nil || tc.Fields == nil {
				t.Fatal("missing fixture fields")
			}
			tc.Fields["values"] = json.RawMessage(`{"messages":[{"type":"human","content":"saved 📚"}]}`)
			body, err := json.Marshal(tc.Fields)
			if err != nil {
				t.Fatal(err)
			}
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.Write(body) }))
			defer server.Close()
			state, err := FetchThreadState(t.Context(), server.Client(), server.URL, "saved")
			if *tc.Valid {
				if err != nil || state == nil || len(state.Messages) != 1 || state.Messages[0].Content != "saved 📚" {
					t.Fatal("expected the saved message")
				}
			} else if err == nil || state != nil {
				t.Fatal("expected no state and an error")
			}
		})
	}
}
