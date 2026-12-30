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
		"":                                   nullDevice(),
		"your-gcp-service-account-path-here": nullDevice(),
		filepath.Join(dir, "missing.json"):   nullDevice(),
		// Docker would otherwise mount a whole directory into the proxy.
		dir: nullDevice(),
	}
	for path, want := range cases {
		env := map[string]string{"GOOGLE_APPLICATION_CREDENTIALS": path}
		if got := vertexCredentialsVolume(env); got != want {
			t.Errorf("vertexCredentialsVolume(%q) = %q, want %q", path, got, want)
		}
	}
}
