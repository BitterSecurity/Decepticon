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

func TestAcknowledgmentWritersReloadAndPreserveOtherChoices(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, false)
	if err := MarkAcked(c.Home, "other-interactive-choice"); err != nil {
		t.Fatal(err)
	}
	// c was loaded before the other writer. Its atomic update must read the
	// current file under the same process lock before replacing the file.
	if err := c.ack(PythonCheckpointMigratedID); err != nil {
		t.Fatal(err)
	}
	if !ackRecorded(t, c.Home, "other-interactive-choice") || !ackRecorded(t, c.Home, PythonCheckpointMigratedID) {
		t.Fatal("stale acknowledgment snapshot erased another decision")
	}
}

func TestCheckpointLockBlocksStartAndOtherAckWriters(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	release, err := acquireCheckpointMigrationLock(home)
	if err != nil {
		t.Fatal(err)
	}
	for name, action := range map[string]func() error{
		"start preparation":           func() error { _, err := PrepareStart(map[string]string{}); return err },
		"standalone start migrations": func() error { return RunAll(map[string]string{}) },
		"checkpoint gate":             func() error { return RequirePythonCheckpointDecision(map[string]string{}) },
		"onboarding ack":              func() error { return MarkAcked(home, "other-interactive-choice") },
	} {
		if err := action(); err == nil || !strings.Contains(err.Error(), "in progress") {
			t.Errorf("%s while migrate lock held = %v", name, err)
		}
	}
	release()
	if err := MarkAcked(home, "other-interactive-choice"); err != nil {
		t.Fatalf("ack after migration lock released: %v", err)
	}
}
