package migrate

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestCheckpointMigrationLockSerializesAndRetainsInode(t *testing.T) {
	home := t.TempDir()
	release, err := acquireCheckpointMigrationLock(home)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := acquireCheckpointMigrationLock(home); err == nil || !strings.Contains(err.Error(), "in progress") {
		release()
		t.Fatalf("second migration lock = %v", err)
	}
	release()
	path := filepath.Join(home, ".python-checkpoint-migration.lock")
	before, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	release, err = acquireCheckpointMigrationLock(home)
	if err != nil {
		t.Fatal(err)
	}
	release()
	after, err := os.Stat(path)
	if err != nil || !os.SameFile(before, after) {
		t.Fatalf("checkpoint lock inode changed across runs: %v", err)
	}
}
