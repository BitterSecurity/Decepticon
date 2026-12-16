package infracontrol

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"golang.org/x/crypto/argon2"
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

func TestRejectPersistedBHCERecreateUsesSelectedRuntime(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX fake container runtime")
	}
	for _, name := range []string{"docker", "podman"} {
		t.Run(name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), name)
			script := "#!/bin/sh\ncase \"$*\" in\n  *'ps -aq bhce'*) echo container123;;\n  *'inspect --format'*) echo '\"BHE_RECREATE_DEFAULT_ADMIN=TRUE\"';;\n  *) exit 9;;\nesac\n"
			if err := os.WriteFile(path, []byte(script), 0o700); err != nil {
				t.Fatal(err)
			}
			b := &DockerComposeBackend{ComposeFile: "compose.yml", EnvFile: ".env", Runtime: containerruntime.Runtime{Name: name, Bin: path, EngineBin: path, ComposeArgs: []string{"compose"}}}
			if err := b.rejectPersistedBHCERecreate(context.Background()); err == nil || !strings.Contains(err.Error(), "one-time admin recreation") {
				t.Fatalf("recreate guard: %v", err)
			}
		})
	}
}

func TestBHCERecreateEnvCaseInsensitive(t *testing.T) {
	for _, env := range [][]string{
		{"BHE_RECREATE_DEFAULT_ADMIN=TRUE"},
		{"bhe_Recreate_Default_Admin=true"},
		{"bhe_recreate_default_admin=false", "BHE_RECREATE_DEFAULT_ADMIN=TRUE"},
	} {
		if !bhceRecreateEnabled(env) {
			t.Fatalf("recreate flag bypassed: %v", env)
		}
	}
}

func TestInstalledBHCEAdminMatchesPersistedDigest(t *testing.T) {
	const secret = "private-admin-secret"
	salt := []byte("0123456789abcdef")
	digest := argon2.IDKey([]byte(secret), salt, 1, 8, 1, 16)
	encoded := fmt.Sprintf("$argon2id$v=19$m=8,t=1,p=1$%s$%s", base64.StdEncoding.EncodeToString(salt), base64.StdEncoding.EncodeToString(digest))
	for _, tc := range []struct {
		name, configured string
		allowed          bool
	}{
		{"matching", secret, true}, {"stale env", "different-secret", false}, {"published env", legacyBHCEAdminPassword, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), ".env")
			if err := os.WriteFile(path, []byte("BHCE_DEFAULT_ADMIN_PASSWORD="+tc.configured+"\n"), 0o600); err != nil {
				t.Fatal(err)
			}
			b := &DockerComposeBackend{EnvFile: path, probeBHCEInstallation: func(context.Context) (bool, error) { return true, nil }}
			b.runBHCEQuery = func(_ context.Context, _ []string, _ string) ([]byte, error) {
				return []byte("argon2|" + encoded + "\n"), nil
			}
			got, err := b.prepareBHCEAdminForActivation(context.Background())
			if (err == nil) != tc.allowed {
				t.Fatalf("allowed=%v error=%v", err == nil, err)
			}
			if tc.allowed && got != secret {
				t.Fatal("verified secret was not preserved")
			}
		})
	}
}

func TestPrepareBHCEAdminDoesNotTrustNonlegacyEnvOverInstalledDatabase(t *testing.T) {
	path := filepath.Join(t.TempDir(), ".env")
	if err := os.WriteFile(path, []byte("BHCE_DEFAULT_ADMIN_PASSWORD=ChangedOnlyInEnv-123!\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	probed := false
	b := &DockerComposeBackend{EnvFile: path, probeBHCEInstallation: func(context.Context) (bool, error) {
		probed = true
		return true, nil
	}}
	if _, err := b.prepareBHCEAdminForActivation(context.Background()); err == nil || !probed {
		t.Fatalf("existing admin was accepted without persisted credential proof: probed=%v error=%v", probed, err)
	}
}

func TestProbeBHCEInstallationStates(t *testing.T) {
	for _, tc := range []struct {
		name, database, table, rows, users string
		installed                          bool
		wantError                          bool
	}{
		{"no database", "f", "t", "t", "f", false, false},
		{"no table", "t", "f", "t", "f", false, false},
		{"no rows", "t", "t", "f", "f", false, false},
		{"partial admin", "t", "t", "f", "t", true, false},
		{"installed", "t", "t", "t", "f", true, false},
		{"query failure", "error", "t", "t", "f", false, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			path := filepath.Join(dir, ".env")
			if err := os.WriteFile(path, []byte("BHCE_POSTGRES_DB=bloodhound\n"), 0o600); err != nil {
				t.Fatal(err)
			}
			calls := 0
			b := &DockerComposeBackend{ComposeFile: filepath.Join(dir, "compose.yml"), EnvFile: path}
			b.runBHCEQuery = func(_ context.Context, args []string, sql string) ([]byte, error) {
				calls++
				if !strings.Contains(strings.Join(args, " "), "exec -T postgres psql") || !strings.HasSuffix(sql, "\n") {
					t.Fatalf("unexpected psql invocation: %v %q", args, sql)
				}
				var result string
				switch {
				case strings.Contains(sql, "pg_database"):
					result = tc.database
					if !strings.Contains(strings.Join(args, " "), "bhce_db=bloodhound") {
						t.Fatal("database name not bound as psql variable")
					}
				case strings.Contains(sql, "public.users"):
					result = tc.users
				case strings.Contains(sql, "to_regclass"):
					result = tc.table
				case strings.Contains(sql, "public.installations"):
					result = tc.rows
				default:
					t.Fatalf("unexpected query: %q", sql)
				}
				if result == "error" {
					return nil, errors.New("probe failed")
				}
				return []byte(result + "\n"), nil
			}
			installed, err := b.hasBHCEInstallation(context.Background())
			if installed != tc.installed || (err != nil) != tc.wantError {
				t.Fatalf("installed=%v error=%v", installed, err)
			}
			if calls == 0 {
				t.Fatal("installation probe did not issue a query")
			}
		})
	}
}
