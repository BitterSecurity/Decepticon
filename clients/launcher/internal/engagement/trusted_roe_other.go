//go:build !linux && !darwin

package engagement

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
)

// os.Root confines Windows workspace reads to the selected engagement. The
// checked handle is read directly, so later path replacements cannot change
// the bytes promoted after operator confirmation.
func readLegacyRoe(workspacePath string) ([]byte, error) {
	root, err := os.OpenRoot(workspacePath)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer root.Close()
	info, err := root.Lstat("plan/roe.json")
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
		return nil, fmt.Errorf("legacy workspace RoE is not a regular file")
	}
	file, err := root.Open("plan/roe.json")
	if err != nil {
		return nil, err
	}
	defer file.Close()
	return readBoundedRegularRoe(file, "legacy workspace RoE")
}

func readTrustedRoe(path string) ([]byte, error) {
	root, err := os.OpenRoot(filepath.Dir(path))
	if err != nil {
		return nil, err
	}
	defer root.Close()
	name := filepath.Base(path)
	info, err := root.Lstat(name)
	if err != nil {
		return nil, err
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
		return nil, fmt.Errorf("trusted RoE is not a regular file: %s", path)
	}
	file, err := root.Open(name)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	return readBoundedRegularRoe(file, "trusted RoE")
}
