package infracontrol

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestPrepareBHCEAdminForActivation(t *testing.T) {
	for _, tc := range []struct {
		name      string
		installed bool
		probeErr  error
		wantError bool
		wantNew   bool
	}{
		{"litellm only", false, nil, false, true},
		{"installed legacy", true, nil, true, false},
		{"probe unavailable", false, context.DeadlineExceeded, true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), ".env")
			const legacy = "DecepticonBhceLocal2026!"
			if err := os.WriteFile(path, []byte("BHCE_DEFAULT_ADMIN_PASSWORD="+legacy+"\n"), 0o600); err != nil {
				t.Fatal(err)
			}
			b := &DockerComposeBackend{EnvFile: path, probeBHCEInstallation: func(context.Context) (bool, error) {
				return tc.installed, tc.probeErr
			}}
			secret, err := b.prepareBHCEAdminForActivation(context.Background())
			if (err != nil) != tc.wantError {
				t.Fatalf("error = %v, want error %v", err, tc.wantError)
			}
			if tc.name == "installed legacy" && (!strings.Contains(err.Error(), "refusing ad activation") || strings.Contains(err.Error(), "BHCE_RECREATE_DEFAULT_ADMIN=true")) {
				t.Fatalf("legacy recovery guidance must fail closed without promising an unverified reset: %v", err)
			}
			if tc.wantNew && (secret == "" || secret == legacy) {
				t.Fatal("legacy admin secret was not replaced")
			}
			body, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			if strings.Contains(string(body), legacy) != !tc.wantNew {
				t.Fatal("persisted credential does not match expected state")
			}
		})
	}
}

func TestProbeBHCEInstallationStates(t *testing.T) {
	for _, tc := range []struct {
		name, database, table, rows string
		installed                   bool
		wantError                   bool
	}{
		{"no database", "f", "t", "t", false, false},
		{"no table", "t", "f", "t", false, false},
		{"no rows", "t", "t", "f", false, false},
		{"installed", "t", "t", "t", true, false},
		{"query failure", "error", "t", "t", false, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			fake := filepath.Join(dir, "docker")
			body := "#!/bin/sh\nquery=$(cat)\ncase \"$query\" in\n  *pg_database*) result=$MOCK_DATABASE;;\n  *to_regclass*) result=$MOCK_TABLE;;\n  *public.installations*) result=$MOCK_ROWS;;\n  *) exit 7;;\nesac\nif [ \"$result\" = error ]; then exit 7; fi\nprintf '%s\\n' \"$result\"\n"
			if err := os.WriteFile(fake, []byte(body), 0o700); err != nil {
				t.Fatal(err)
			}
			path := filepath.Join(dir, ".env")
			if err := os.WriteFile(path, []byte("BHCE_POSTGRES_DB=bloodhound\n"), 0o600); err != nil {
				t.Fatal(err)
			}
			t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
			t.Setenv("MOCK_DATABASE", tc.database)
			t.Setenv("MOCK_TABLE", tc.table)
			t.Setenv("MOCK_ROWS", tc.rows)
			b := &DockerComposeBackend{ComposeFile: filepath.Join(dir, "compose.yml"), EnvFile: path}
			installed, err := b.hasBHCEInstallation(context.Background())
			if installed != tc.installed || (err != nil) != tc.wantError {
				t.Fatalf("installed=%v error=%v", installed, err)
			}
		})
	}
}
