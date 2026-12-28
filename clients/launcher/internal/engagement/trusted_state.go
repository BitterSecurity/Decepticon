package engagement

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

// TrustedStateRoot is the host-owned directory holding authorization state
// outside the engagement workspace. Compose mounts it only into runtime
// services (never the sandbox), so a shared-workspace sandbox cannot rewrite
// the approved RoE or approval receipts.
func TrustedStateRoot(home string) string {
	return filepath.Join(home, "trusted")
}

func trustedRoePath(home, slug string) string {
	return filepath.Join(TrustedStateRoot(home), slug, "roe.json")
}

func trustedStartedPath(home, slug string) string {
	return filepath.Join(TrustedStateRoot(home), slug, ".started")
}

// MarkTrustedStarted records the scope lock outside the sandbox-writable
// workspace so deleting plan/.started from the sandbox cannot reopen draft
// scope editing.
func MarkTrustedStarted(home, slug string) error {
	if err := validateTrustedSlug(slug); err != nil {
		return err
	}
	destination := trustedStartedPath(home, slug)
	if _, err := os.Lstat(destination); err == nil {
		return nil
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return writeRegularFileAtomic(destination, []byte(time.Now().UTC().Format(time.RFC3339)+"\n"), 0o600)
}

// TrustedStarted reports whether the trusted scope lock exists.
func TrustedStarted(home, slug string) bool {
	info, err := os.Lstat(trustedStartedPath(home, slug))
	return err == nil && info.Mode()&os.ModeSymlink == 0 && info.Mode().IsRegular()
}

func writeRegularFileAtomic(path string, raw []byte, mode os.FileMode) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	temp, err := os.CreateTemp(dir, ".roe-")
	if err != nil {
		return err
	}
	tempName := temp.Name()
	defer os.Remove(tempName)
	if err := temp.Chmod(mode); err != nil {
		_ = temp.Close()
		return err
	}
	if _, err := temp.Write(raw); err != nil {
		_ = temp.Close()
		return err
	}
	if err := temp.Sync(); err != nil {
		_ = temp.Close()
		return err
	}
	if err := temp.Close(); err != nil {
		return err
	}
	return os.Rename(tempName, path)
}

func validateTrustedSlug(slug string) error {
	if !slugRe.MatchString(slug) {
		return fmt.Errorf("invalid engagement slug for trusted state: %q", slug)
	}
	return nil
}

func writeTrustedRoe(home, slug string, raw []byte, overwrite bool) error {
	if err := validateTrustedSlug(slug); err != nil {
		return err
	}
	destination := trustedRoePath(home, slug)
	if info, err := os.Lstat(destination); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("trusted RoE path is not a regular file: %s", destination)
		}
		if !overwrite {
			existing, err := os.ReadFile(destination)
			if err != nil {
				return err
			}
			if bytes.Equal(existing, raw) {
				return nil
			}
			return fmt.Errorf("trusted RoE already exists with different bytes: %s", destination)
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	if overwrite {
		return writeRegularFileAtomic(destination, raw, 0o600)
	}
	dir := filepath.Dir(destination)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	temp, err := os.CreateTemp(dir, ".roe-")
	if err != nil {
		return err
	}
	tempName := temp.Name()
	defer os.Remove(tempName)
	if err := temp.Chmod(0o600); err != nil {
		_ = temp.Close()
		return err
	}
	if _, err := temp.Write(raw); err != nil {
		_ = temp.Close()
		return err
	}
	if err := temp.Sync(); err != nil {
		_ = temp.Close()
		return err
	}
	if err := temp.Close(); err != nil {
		return err
	}
	if err := os.Link(tempName, destination); err != nil {
		if !errors.Is(err, os.ErrExist) {
			return err
		}
		existing, readErr := os.ReadFile(destination)
		if readErr != nil {
			return readErr
		}
		if bytes.Equal(existing, raw) {
			return nil
		}
		return fmt.Errorf("trusted RoE already exists with different bytes: %s", destination)
	}
	return nil
}

func writeWorkspaceRoe(workspacePath string, raw []byte) error {
	plan := filepath.Join(workspacePath, "plan")
	if err := os.MkdirAll(plan, 0o700); err != nil {
		return err
	}
	info, err := os.Lstat(plan)
	if err != nil {
		return err
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return fmt.Errorf("plan path is not a real directory: %s", plan)
	}
	destination := filepath.Join(plan, "roe.json")
	if info, err := os.Lstat(destination); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("plan/roe.json is not a regular file: %s", destination)
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return writeRegularFileAtomic(destination, raw, 0o600)
}

// SyncTrustedRoe makes the trusted copy authoritative before runtime startup.
// A legacy engagement with only a workspace copy is migrated once. If the
// trusted copy exists and the workspace copy is missing or differs, the
// workspace copy is restored from trusted bytes (never the reverse).
func SyncTrustedRoe(home, slug, workspacePath string) error {
	if err := validateTrustedSlug(slug); err != nil {
		return err
	}
	trusted := trustedRoePath(home, slug)
	workspaceRoe := filepath.Join(workspacePath, "plan", "roe.json")
	if info, err := os.Lstat(trusted); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("trusted RoE path is not a regular file: %s", trusted)
		}
		trustedBytes, err := os.ReadFile(trusted)
		if err != nil {
			return err
		}
		workspaceBytes, readErr := os.ReadFile(workspaceRoe)
		if readErr == nil && bytes.Equal(workspaceBytes, trustedBytes) {
			return nil
		}
		if readErr != nil && !errors.Is(readErr, os.ErrNotExist) {
			return readErr
		}
		return writeWorkspaceRoe(workspacePath, trustedBytes)
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	workspaceBytes, err := os.ReadFile(workspaceRoe)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	return writeTrustedRoe(home, slug, workspaceBytes, false)
}
