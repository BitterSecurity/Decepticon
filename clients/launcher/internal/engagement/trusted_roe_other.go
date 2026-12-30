//go:build !linux && !darwin

package engagement

import (
	"errors"
	"fmt"
	"io"
	"os"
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
	opened, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if !opened.Mode().IsRegular() {
		return nil, fmt.Errorf("legacy workspace RoE is not a regular file")
	}
	if opened.Size() > maxRoeBytes {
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
