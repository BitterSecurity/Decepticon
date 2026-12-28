package migrate

import (
	"fmt"
	"os"
	"path/filepath"
	"sync"
)

// The lock file is retained between runs: removing it could let a second
// process lock a new inode while the first process still holds the old one.
func acquireCheckpointMigrationLock(home string) (func(), error) {
	if err := os.MkdirAll(home, 0o700); err != nil {
		return nil, fmt.Errorf("prepare checkpoint migration lock: %w", err)
	}
	path := filepath.Join(home, ".python-checkpoint-migration.lock")
	if info, err := os.Lstat(path); err == nil && !info.Mode().IsRegular() {
		return nil, fmt.Errorf("checkpoint migration lock is not a regular file")
	} else if err != nil && !os.IsNotExist(err) {
		return nil, fmt.Errorf("inspect checkpoint migration lock: %w", err)
	}
	file, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, fmt.Errorf("open checkpoint migration lock: %w", err)
	}
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		file.Close()
		return nil, fmt.Errorf("checkpoint migration lock is not a regular file: %v", err)
	}
	unlock, err := lockCheckpointFile(file)
	if err != nil {
		file.Close()
		return nil, err
	}
	var once sync.Once
	return func() {
		once.Do(func() {
			unlock()
			file.Close()
		})
	}, nil
}
