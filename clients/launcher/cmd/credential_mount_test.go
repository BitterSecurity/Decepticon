package cmd

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"
)

func TestCredentialMountFallbackWindowsUsesBindableEmptyFile(t *testing.T) {
	home := t.TempDir()
	got, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	if got == "NUL" || !filepath.IsAbs(got) || filepath.Dir(got) != home {
		t.Fatalf("Windows credential fallback must be an absolute file path, got %q", got)
	}
	info, err := os.Stat(got)
	if err != nil {
		t.Fatal(err)
	}
	if !info.Mode().IsRegular() || info.Size() != 0 {
		t.Fatalf("Windows credential fallback must be an empty regular file, got %v", info.Mode())
	}
}

func TestCredentialMountFallbackWindowsPreservesExistingFile(t *testing.T) {
	home := t.TempDir()
	path := filepath.Join(home, emptyCredentialFileName)
	want := []byte("existing user data")
	if err := os.WriteFile(path, want, 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("nonempty existing file must be rejected")
	}
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(want) {
		t.Fatalf("existing file changed: got %q, want %q", got, want)
	}
}

func TestCredentialMountFallbackWindowsReusesEmptyRegularFile(t *testing.T) {
	home := t.TempDir()
	first, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	second, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	if first != second {
		t.Fatalf("fallback path changed: %q then %q", first, second)
	}
	info, err := os.Lstat(second)
	if err != nil {
		t.Fatal(err)
	}
	if !info.Mode().IsRegular() || info.Size() != 0 {
		t.Fatalf("fallback is not a zero-byte regular file: %v", info.Mode())
	}
}

func TestCredentialMountFallbackWindowsRejectsSymlink(t *testing.T) {
	home := t.TempDir()
	target := filepath.Join(home, "user-data")
	want := []byte("existing user data")
	if err := os.WriteFile(target, want, 0o600); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(home, emptyCredentialFileName)
	if err := os.Symlink(target, path); err != nil {
		t.Skipf("symlinks are unavailable: %v", err)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("symlink placeholder must be rejected")
	}
	got, err := os.ReadFile(target)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(want) {
		t.Fatalf("symlink target changed: got %q, want %q", got, want)
	}
}

func TestCredentialMountFallbackWindowsRejectsJunction(t *testing.T) {
	if runtime.GOOS != "windows" {
		t.Skip("Windows junctions are unavailable on this host")
	}
	home := t.TempDir()
	target := filepath.Join(home, "user-directory")
	if err := os.Mkdir(target, 0o700); err != nil {
		t.Fatal(err)
	}
	marker := filepath.Join(target, "keep.txt")
	if err := os.WriteFile(marker, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(home, emptyCredentialFileName)
	if output, err := exec.Command("cmd", "/c", "mklink", "/J", link, target).CombinedOutput(); err != nil {
		t.Skipf("junctions are unavailable: %v: %s", err, output)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("junction placeholder must be rejected")
	}
	content, err := os.ReadFile(marker)
	if err != nil {
		t.Fatal(err)
	}
	if string(content) != "keep" {
		t.Fatalf("junction target changed: %q", content)
	}
}

func TestCredentialMountFallbackUnixKeepsDevNull(t *testing.T) {
	home := t.TempDir()
	got, err := credentialMountFallbackFor("linux", home)
	if err != nil {
		t.Fatal(err)
	}
	if got != "/dev/null" {
		t.Fatalf("Unix credential fallback = %q, want /dev/null", got)
	}
	if _, err := os.Stat(filepath.Join(home, emptyCredentialFileName)); !os.IsNotExist(err) {
		t.Fatalf("Unix credential fallback must not create a placeholder: %v", err)
	}
}
