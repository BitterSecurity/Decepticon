package compose

import (
	"encoding/json"
	"os"
	"path/filepath"
	stdRuntime "runtime"
	"strings"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

func TestParsePsRows(t *testing.T) {
	cases := []struct {
		name, input string
		want        int
		failed      bool
	}{
		{"empty", "", 0, false},
		{"array", `[{"Name":"a"},{"Name":"b"}]`, 2, false},
		{"lines", "{\"Name\":\"a\"}\n{\"Name\":\"b\"}\n", 2, false},
		{"null", "null", 0, true},
		{"invalid", "{bad}", 0, true},
		{"scalar-array", `[1]`, 0, true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rows, err := parsePsRows([]byte(tc.input))
			if (err != nil) != tc.failed {
				t.Fatalf("error = %v", err)
			}
			if tc.failed {
				return
			}
			if len(rows) != tc.want {
				t.Fatalf("rows = %d, want %d", len(rows), tc.want)
			}
			encoded, err := json.Marshal(rows)
			if err != nil || len(encoded) == 0 || encoded[0] != '[' {
				t.Fatalf("JSON array = %s, %v", encoded, err)
			}
		})
	}
}

func TestQuerySeparatesComposeDiagnosticsFromJSON(t *testing.T) {
	if stdRuntime.GOOS == "windows" {
		t.Skip("shell fixture requires a POSIX host")
	}
	bin := filepath.Join(t.TempDir(), "compose")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\necho 'compose provider notice' >&2\necho '[{\"State\":\"running\"}]'\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	c := &Compose{Runtime: runtime.Runtime{Name: "podman", Bin: bin}}
	rows, err := c.PsJSON()
	if err != nil {
		t.Fatal(err)
	}
	if len(rows) != 1 || !strings.Contains(string(rows[0]), `"running"`) {
		t.Fatalf("Compose rows = %s", rows)
	}
}

func TestQueryIncludesComposeErrorOutput(t *testing.T) {
	if stdRuntime.GOOS == "windows" {
		t.Skip("shell fixture requires a POSIX host")
	}
	bin := filepath.Join(t.TempDir(), "compose")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\necho 'compose failed' >&2\nexit 1\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	c := &Compose{Runtime: runtime.Runtime{Name: "podman", Bin: bin}}
	_, err := c.PsJSON()
	if err == nil || !strings.Contains(err.Error(), "compose failed") {
		t.Fatalf("query error = %v", err)
	}
}
