//go:build linux || darwin

package migrate

import (
	"os"
	"path/filepath"
	"testing"

	"golang.org/x/sys/unix"
)

func TestMarkerLookupKeepsOpenedDirectoryAfterReplacement(t *testing.T) {
	home := t.TempDir()
	directory := filepath.Join(home, "telemetry")
	if err := os.Mkdir(directory, 0o700); err != nil {
		t.Fatal(err)
	}
	marker := filepath.Join(directory, "opt_out")
	if err := os.WriteFile(marker, []byte("keep refusal\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	homeFD, err := unix.Open(home, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Close(homeFD)
	directoryFD, err := unix.Openat(homeFD, "telemetry", unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer unix.Close(directoryFD)
	moved := filepath.Join(home, "saved-telemetry")
	target := filepath.Join(home, "target")
	if err := os.Mkdir(target, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(directory, moved); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, directory); err != nil {
		t.Fatal(err)
	}
	if !markerExistsAt(directoryFD) {
		t.Fatal("opened refusal marker was lost after pathname replacement")
	}
	if content, err := os.ReadFile(filepath.Join(moved, "opt_out")); err != nil || string(content) != "keep refusal\n" {
		t.Fatalf("saved marker changed: %q, %v", content, err)
	}
	if files, err := os.ReadDir(target); err != nil || len(files) != 0 {
		t.Fatalf("replacement directory changed: %v, %v", files, err)
	}
}

func TestMarkerLookupAcceptsConfiguredHomeSymlink(t *testing.T) {
	root := t.TempDir()
	home := filepath.Join(root, "home")
	if err := os.Mkdir(home, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(home, "telemetry"), 0o700); err != nil {
		t.Fatal(err)
	}
	configured := filepath.Join(root, "configured-home")
	if err := os.Symlink(home, configured); err != nil {
		t.Fatal(err)
	}
	if hasOptOutMarker(configured) {
		t.Fatal("empty configured home incorrectly blocks reconsent")
	}
	if err := os.WriteFile(filepath.Join(home, "telemetry", "opt_out"), []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	if !hasOptOutMarker(configured) {
		t.Fatal("configured home link lost saved refusal")
	}
}
