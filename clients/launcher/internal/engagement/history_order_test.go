package engagement

import (
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// An older conversation may have the most recent edit. QuantumAgent's
// default sort key differs between its memory and PostgreSQL stores.
func TestNameLookupOrder(t *testing.T) {
	for _, tc := range []struct {
		name     string
		scenario string
		want     string
	}{
		{"same name", "", "edited"},
		{"different name", "different", "created"},
		{"unreadable state", "state", ""},
		{"unreadable run", "run", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch r.URL.Path {
				case "/threads/search":
					var query map[string]any
					if err := json.NewDecoder(r.Body).Decode(&query); err != nil {
						t.Error(err)
						return
					}
					// Emulate the creation-order default only for the sorting case.
					byUpdate := query["sort_by"] == "updated_at" && query["sort_order"] == "desc"
					if tc.scenario != "" || byUpdate {
						io.WriteString(w, `[{"thread_id":"edited"},{"thread_id":"created"}]`)
					} else {
						io.WriteString(w, `[{"thread_id":"created"},{"thread_id":"edited"}]`)
					}
				case "/threads/edited/state", "/threads/created/state":
					if r.URL.Path == "/threads/edited/state" && tc.scenario == "state" {
						http.Error(w, "private-marker", http.StatusForbidden)
						return
					}
					io.WriteString(w, `{"values":{"engagement_name":"saved"}}`)
				case "/threads/edited/runs", "/threads/created/runs":
					if r.URL.Path == "/threads/edited/runs" {
						switch tc.scenario {
						case "run":
							io.WriteString(w, `[]`)
							return
						case "different":
							io.WriteString(w, `[{"run_id":"r","kwargs":{"input":{"engagement_name":"other"}}}]`)
							return
						}
					}
					io.WriteString(w, `[{"run_id":"r"}]`)
				default:
					t.Error("unexpected request")
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			got, err := ResolveThreadID(t.Context(), server.Client(), server.URL, "saved")
			if tc.want == "" {
				if got != "" || err == nil || !strings.Contains(err.Error(), "incomplete") || strings.Contains(err.Error(), "private-marker") {
					t.Fatal("unresolved newer result must not select another conversation or disclose details")
				}
			} else if err != nil || got != tc.want {
				t.Fatalf("got %q, %v, want %q", got, err, tc.want)
			}
		})
	}
}
