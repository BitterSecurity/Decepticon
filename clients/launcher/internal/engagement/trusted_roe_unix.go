//go:build linux || darwin

package engagement

import (
	"fmt"
	"io"
	"os"
	"path/filepath"

	"golang.org/x/sys/unix"
)

// readLegacyRoe keeps the checked file descriptor fixed while the sandbox may
// change the workspace. O_NOFOLLOW closes the Lstat/ReadFile symlink race and
// O_NONBLOCK prevents a swapped FIFO from hanging an operator start.
func readLegacyRoe(workspacePath string) ([]byte, error) {
	workspace, err := unix.Open(workspacePath, unix.O_RDONLY|unix.O_CLOEXEC|unix.O_DIRECTORY|unix.O_NOFOLLOW, 0)
	if err == unix.ENOENT {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer unix.Close(workspace)
	plan, err := unix.Openat(workspace, "plan", unix.O_RDONLY|unix.O_CLOEXEC|unix.O_DIRECTORY|unix.O_NOFOLLOW, 0)
	if err == unix.ENOENT {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer unix.Close(plan)
	fileDescriptor, err := unix.Openat(plan, "roe.json", unix.O_RDONLY|unix.O_CLOEXEC|unix.O_NONBLOCK|unix.O_NOFOLLOW, 0)
	if err == unix.ENOENT {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fileDescriptor), filepath.Join(workspacePath, "plan", "roe.json"))
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("legacy workspace RoE is not a regular file: %s", file.Name())
	}
	if info.Size() > maxRoeBytes {
		return nil, fmt.Errorf("legacy workspace RoE exceeds the 1 MiB limit")
	}
	raw, err := io.ReadAll(io.LimitReader(file, maxRoeBytes+1))
	if err != nil {
		return nil, err
	}
	if len(raw) > maxRoeBytes {
		return nil, fmt.Errorf("legacy workspace RoE exceeds the 1 MiB limit")
	}
	return raw, nil
}
