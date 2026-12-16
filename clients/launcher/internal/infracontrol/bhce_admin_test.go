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
		{"precreated database", false, nil, false, true},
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
