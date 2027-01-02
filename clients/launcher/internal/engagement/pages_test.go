package engagement

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"strings"
	"testing"
)

func TestSavedConversationPages(t *testing.T) {
	data, err := os.ReadFile("../../../../contracts/history/pages.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name, Lookup string
		Count        int
		Legacy       bool
	}
	if err := json.Unmarshal(data, &cases); err != nil || len(cases) == 0 {
		t.Fatalf("invalid page cases: %v", err)
	}
	for _, tc := range cases {
		t.Run(tc.Name, func(t *testing.T) {
			mux := http.NewServeMux()
			mux.HandleFunc("POST /threads/search", func(w http.ResponseWriter, r *http.Request) {
				var q struct{ Limit, Offset int }
				if err := json.NewDecoder(r.Body).Decode(&q); err != nil || q.Limit != 100 || q.Offset != 0 {
					t.Errorf("unexpected page %+v: %v", q, err)
					http.Error(w, "bad page", 400)
					return
				}
				rows := make([]map[string]string, min(tc.Count, 100))
				for i := range rows {
					rows[i] = map[string]string{"thread_id": strconv.Itoa(i)}
				}
				if !tc.Legacy {
					w.Header().Set("X-Pagination-Total", strconv.Itoa(min(tc.Count, 101)))
					if tc.Count > 100 {
						w.Header().Set("X-Pagination-Next", "100")
					}
				}
				json.NewEncoder(w).Encode(rows)
			})
			mux.HandleFunc("GET /threads/{id}/state", func(w http.ResponseWriter, r *http.Request) {
				name := "other"
				if r.PathValue("id") == strconv.Itoa(tc.Count-1) {
					name = "saved"
				}
				fmt.Fprintf(w, `{"values":{"engagement_name":%q}}`, name)
			})
			mux.HandleFunc("GET /threads/{id}/runs", func(w http.ResponseWriter, r *http.Request) {
				io.WriteString(w, `[{"run_id":"r"}]`)
			})
			server := httptest.NewServer(mux)
			defer server.Close()
			got, err := ResolveThreadID(t.Context(), server.Client(), server.URL, "saved")
			switch tc.Lookup {
			case "found":
				if err != nil || got != strconv.Itoa(tc.Count-1) {
					t.Fatalf("last row: %q, %v", got, err)
				}
			case "absent", "incomplete":
				want := "no thread found"
				if tc.Lookup == "incomplete" {
					want = "thread lookup incomplete"
				}
				if got != "" || err == nil || !strings.Contains(err.Error(), want) {
					t.Fatalf("want %s, got %q, %v", tc.Lookup, got, err)
				}
			default:
				t.Fatalf("unknown lookup %q", tc.Lookup)
			}
		})
	}
}
