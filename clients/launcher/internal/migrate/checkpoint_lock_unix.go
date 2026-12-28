//go:build !windows

package migrate

import (
	"fmt"
	"os"

	"golang.org/x/sys/unix"
)

func lockCheckpointFile(file *os.File) (func(), error) {
	if err := unix.Flock(int(file.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		return nil, fmt.Errorf("another checkpoint migration is in progress or its lock is unavailable: %w", err)
	}
	return func() { _ = unix.Flock(int(file.Fd()), unix.LOCK_UN) }, nil
}
