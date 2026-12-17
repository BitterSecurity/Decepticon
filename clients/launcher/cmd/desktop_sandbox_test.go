package cmd

import (
	"path/filepath"
	"testing"
)

func TestValidateDesktopSandboxMounts(t *testing.T) {
	good := []byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/workspace"}]`)
	if err := validateDesktopSandboxMounts(good, "/home/user/.decepticon/workspace/first"); err != nil {
		t.Fatal(err)
	}
	for _, data := range [][]byte{
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/second","Destination":"/workspace"}]`),
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/other"}]`),
		[]byte(`not-json`),
	} {
		if err := validateDesktopSandboxMounts(data, "/home/user/.decepticon/workspace/first"); err == nil {
			t.Fatalf("accepted unsafe sandbox mounts: %s", data)
		}
	}
}

func TestMountSourceMatchesWorkspace(t *testing.T) {
	tests := []struct {
		name     string
		source   string
		expected string
		want     bool
	}{
		{
			name:     "matching Unix paths",
			source:   "/home/user/.decepticon/workspace/first",
			expected: "/home/user/.decepticon/workspace/first",
			want:     true,
		},
		{
			name:     "mismatched Unix paths",
			source:   "/home/user/.decepticon/workspace/second",
			expected: "/home/user/.decepticon/workspace/first",
			want:     false,
		},
		{
			name:     "matching Windows drive-letter paths",
			source:   `C:\Users\foo\.decepticon\workspace\first`,
			expected: `C:\Users\foo\.decepticon\workspace\first`,
			want:     true,
		},
		{
			name:     "mismatched Windows drive-letter paths",
			source:   `C:\Users\foo\.decepticon\workspace\second`,
			expected: `C:\Users\foo\.decepticon\workspace\first`,
			want:     false,
		},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got := mountSourceMatchesWorkspace(tt.source, tt.expected)
			if got != tt.want {
				t.Errorf("mountSourceMatchesWorkspace(%q, %q) = %v; want %v",
					tt.source, tt.expected, got, tt.want)
			}
		})
	}
}

func TestNormalizeWindowsMountPathEquivalence(t *testing.T) {
	// Docker Desktop reports bind-mount sources either as native Windows
	// paths or as WSL paths. Both forms must normalize to the same value.
	wslPath := `/run/desktop/mnt/host/c/Users/foo/.decepticon/workspace/first`
	nativePath := `C:\Users\foo\.decepticon\workspace\first`
	if got := normalizeWindowsMountPath(wslPath); got != normalizeWindowsMountPath(nativePath) {
		t.Errorf("normalizeWindowsMountPath(%q) = %q; want %q",
			wslPath, got, normalizeWindowsMountPath(nativePath))
	}
	// Semantically-equivalent path with a different drive letter must differ.
	want := normalizeWindowsMountPath(`C:\Users\foo\.decepticon\workspace\first`)
	if got := normalizeWindowsMountPath(`C:\Users\bar\.decepticon\workspace\second`); got == want {
		t.Errorf("normalizeWindowsMountPath: different engagement paths should not normalize equally; got %q", got)
	}
	// filepath.Clean normalizes redundant separators.
	if got := normalizeWindowsMountPath(`/run/desktop/mnt/host/c//Users//foo/`); got != filepath.Clean(`c/Users/foo`) {
		t.Errorf("normalizeWindowsMountPath(%q) = %q; want %q",
			"/run/desktop/mnt/host/c//Users//foo/", got, filepath.Clean("c/Users/foo"))
	}
}
