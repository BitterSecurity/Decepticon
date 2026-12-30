//go:build linux || darwin

package engagement

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestLegacyRoeReaderRefusesSymlinkAndFIFO(t *testing.T) {
	workspace := t.TempDir()
	plan := filepath.Join(workspace, "plan")
	if err := os.Mkdir(plan, 0o700); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(t.TempDir(), "outside.json")
	if err := os.WriteFile(outside, []byte(`{"scope":"outside"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(plan, "roe.json")
	if err := os.Symlink(outside, path); err != nil {
		t.Fatal(err)
	}
	if _, err := readLegacyRoe(workspace); err == nil {
		t.Fatal("symlinked workspace RoE was read")
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := unix.Mkfifo(path, 0o600); err != nil {
		t.Fatal(err)
	}
	result := make(chan error, 1)
	go func() {
		_, err := readLegacyRoe(workspace)
		result <- err
	}()
	select {
	case err := <-result:
		if err == nil {
			t.Fatal("FIFO workspace RoE was read")
		}
	case <-time.After(time.Second):
		t.Fatal("FIFO workspace RoE blocked the operator start")
	}
}
