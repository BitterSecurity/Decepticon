//go:build linux || darwin

package engagement

import (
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
	return readBoundedRegularRoe(file, "legacy workspace RoE")
}

func readTrustedRoe(path string) ([]byte, error) {
	fileDescriptor, err := unix.Open(path, unix.O_RDONLY|unix.O_CLOEXEC|unix.O_NONBLOCK|unix.O_NOFOLLOW, 0)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fileDescriptor), path)
	defer file.Close()
	return readBoundedRegularRoe(file, "trusted RoE")
}
