package migrate

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestAckPostRenameSyncFailureRetainsVisibleChoiceAndRetries(t *testing.T) {
	home := t.TempDir()
	c := &Ctx{ackPath: filepath.Join(home, ackFileName)}
	if err := c.loadAcks(); err != nil {
		t.Fatal(err)
	}
	if err := c.ack("earlier-choice"); err != nil {
		t.Fatal(err)
	}
	if err := c.ack(PythonCheckpointDeclinedID); err != nil {
		t.Fatal(err)
	}
	replaceDecline := func(key string) bool { return key == PythonCheckpointDeclinedID }
	syncFailure := errors.New("injected directory sync failure")
	c.syncAckDir = func(string) error { return syncFailure }
	if err := c.ackChanges([]string{PythonCheckpointMigratedID}, replaceDecline); !errors.Is(err, syncFailure) {
		t.Fatalf("post-rename sync failure = %v", err)
	}
	if !c.Acked("earlier-choice") || !c.Acked(PythonCheckpointMigratedID) || c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("visible replacement and in-memory acknowledgments diverged")
	}
	data, err := os.ReadFile(c.ackPath)
	if err != nil {
		t.Fatal(err)
	}
	var persisted map[string]string
	if err := json.Unmarshal(data, &persisted); err != nil {
		t.Fatal(err)
	}
	if persisted["earlier-choice"] != "acked" || persisted[PythonCheckpointMigratedID] != "acked" || persisted[PythonCheckpointDeclinedID] != "" {
		t.Fatalf("post-rename replacement lost a choice: %v", persisted)
	}
	c.syncAckDir = nil
	if err := c.ackChanges([]string{PythonCheckpointMigratedID}, replaceDecline); err != nil {
		t.Fatalf("retry of visible replacement = %v", err)
	}
	if matches, err := filepath.Glob(filepath.Join(home, ".migrations-*.tmp")); err != nil || len(matches) != 0 {
		t.Fatalf("temporary acknowledgment files after retry: %v, %v", matches, err)
	}
}
