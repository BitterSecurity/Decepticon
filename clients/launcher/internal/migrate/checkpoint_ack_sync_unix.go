//go:build !windows

package migrate

import (
	"os"
	"path/filepath"
)

// syncAckParentDirectory persists the renamed acknowledgment's directory
// entry after its file contents were synced. An error leaves the replacement
// visible but its survival across a crash unconfirmed.
func syncAckParentDirectory(path string) error {
	dir, err := os.Open(filepath.Dir(path))
	if err != nil {
		return err
	}
	syncErr := dir.Sync()
	closeErr := dir.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}
