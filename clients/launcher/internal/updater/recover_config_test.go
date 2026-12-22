package updater

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
)

func TestRecoverReleaseConfig(t *testing.T) {
	const compose = "services: {}\n"
	const liteLLM = "model_list: []\n"
	const tag = "v2.2.2"
	for _, tc := range []struct {
		name, existing, wantError string
		tamper, missingManifest   bool
	}{
		{name: "exact_release"},
		{name: "operator_config_preserved", existing: "model_list: [custom]\n"},
		{name: "mismatched_compose_publishes_nothing", tamper: true, wantError: "checksum mismatch"},
		{name: "missing_manifest_fails_closed", missingManifest: true, wantError: "no published configuration manifest"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := t.TempDir()
			if tc.existing != "" {
				target := filepath.Join(root, "config", "litellm.yaml")
				if err := os.Mkdir(filepath.Dir(target), 0o700); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(target, []byte(tc.existing), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			var requests atomic.Int64
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests.Add(1)
				switch r.URL.Path {
				case "/releases/tags/" + tag:
					release := Release{TagName: tag}
					if !tc.missingManifest {
						release.Assets = []Asset{{Name: ConfigManifestAsset, BrowserDownloadURL: "http://" + r.Host + "/manifest"}}
					}
					_ = json.NewEncoder(w).Encode(release)
				case "/manifest":
					fmt.Fprintf(w, "%x  docker-compose.yml\n%x  config/litellm.yaml\n", sha256.Sum256([]byte(compose)), sha256.Sum256([]byte(liteLLM)))
				case "/" + tag + "/config/litellm.yaml":
					if tc.existing != "" {
						t.Error("recovery requested operator-owned existing configuration")
					}
					fmt.Fprint(w, liteLLM)
				case "/" + tag + "/docker-compose.yml":
					if tc.tamper {
						fmt.Fprint(w, "different release compose")
					} else {
						fmt.Fprint(w, compose)
					}
				default:
					t.Errorf("unexpected release request %s", r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			err := recoverReleaseConfig(context.Background(), root, tag, server.URL, server.URL)
			composePath := filepath.Join(root, "docker-compose.yml")
			modelPath := filepath.Join(root, "config", "litellm.yaml")
			if tc.wantError != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantError) {
					t.Fatalf("expected %q, got %v", tc.wantError, err)
				}
				for _, path := range []string{composePath, modelPath} {
					if _, err := os.Stat(path); !os.IsNotExist(err) {
						t.Fatalf("verification failure published %s: %v", path, err)
					}
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			wantModels := liteLLM
			if tc.existing != "" {
				wantModels = tc.existing
			}
			for path, expected := range map[string]string{composePath: compose, modelPath: wantModels} {
				actual, err := os.ReadFile(path)
				if err != nil || string(actual) != expected {
					t.Fatalf("%s = %q, %v; want %q", path, actual, err, expected)
				}
			}
			count := requests.Load()
			if err := recoverReleaseConfig(context.Background(), root, tag, server.URL, server.URL); err != nil || requests.Load() != count {
				t.Fatalf("complete config contacted the release server or failed: %v", err)
			}
		})
	}
}
