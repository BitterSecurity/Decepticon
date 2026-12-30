package cmd

import (
	"os"
	"path/filepath"
	"testing"
)

func TestVertexCredentialsVolume(t *testing.T) {
	dir := t.TempDir()
	key := filepath.Join(dir, "sa.json")
	if err := os.WriteFile(key, []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	cases := map[string]string{
		key:                                  key,
		"":                                   "fallback",
		"your-gcp-service-account-path-here": "fallback",
		filepath.Join(dir, "missing.json"):   "fallback",
		// Docker would otherwise mount a whole directory into the proxy.
		dir: "fallback",
	}
	for path, want := range cases {
		env := map[string]string{"GOOGLE_APPLICATION_CREDENTIALS": path}
		if got := vertexCredentialsVolume(env, "fallback"); got != want {
			t.Errorf("vertexCredentialsVolume(%q) = %q, want %q", path, got, want)
		}
	}
}
