//go:build windows

package migrate

import (
	"fmt"
	"os"

	"golang.org/x/sys/windows"
)

func lockCheckpointFile(file *os.File) (func(), error) {
	var overlapped windows.Overlapped
	flags := uint32(windows.LOCKFILE_EXCLUSIVE_LOCK | windows.LOCKFILE_FAIL_IMMEDIATELY)
	if err := windows.LockFileEx(windows.Handle(file.Fd()), flags, 0, 1, 0, &overlapped); err != nil {
		return nil, fmt.Errorf("another checkpoint migration is in progress or its lock is unavailable: %w", err)
	}
	return func() {
		_ = windows.UnlockFileEx(windows.Handle(file.Fd()), 0, 1, 0, &overlapped)
	}, nil
}
