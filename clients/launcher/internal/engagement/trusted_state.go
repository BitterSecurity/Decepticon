package engagement

import (
	"bytes"
	"crypto/rand"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"time"
)

const maxRoeBytes = 1024 * 1024

func legacyRoeBytes(workspacePath string) ([]byte, error) {
	return readLegacyRoe(workspacePath)
}

func readBoundedRegularRoe(file *os.File, description string) ([]byte, error) {
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("%s is not a regular file: %s", description, file.Name())
	}
	if info.Size() > maxRoeBytes {
		return nil, fmt.Errorf("%s exceeds the 1 MiB limit", description)
	}
	raw, err := io.ReadAll(io.LimitReader(file, maxRoeBytes+1))
	if err != nil {
		return nil, err
	}
	if len(raw) > maxRoeBytes {
		return nil, fmt.Errorf("%s exceeds the 1 MiB limit", description)
	}
	return raw, nil
}

// LegacyRoeDigest identifies a scope that has never been approved into host
// trusted state. An existing trusted RoE is never replaced by this path.
func LegacyRoeDigest(home, slug, workspacePath string) (string, error) {
	if err := validateTrustedSlug(slug); err != nil {
		return "", err
	}
	if info, err := os.Lstat(trustedRoePath(home, slug)); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return "", fmt.Errorf("trusted RoE path is not a regular file")
		}
		return "", nil
	} else if !errors.Is(err, os.ErrNotExist) {
		return "", err
	}
	raw, err := legacyRoeBytes(workspacePath)
	if err != nil || raw == nil {
		return "", err
	}
	return fmt.Sprintf("%x", sha256.Sum256(raw)), nil
}

// ApproveLegacyRoe promotes only the exact bytes the operator reviewed.
func ApproveLegacyRoe(home, slug, workspacePath, digest string) error {
	current, err := LegacyRoeDigest(home, slug, workspacePath)
	if err != nil {
		return err
	}
	if current == "" || current != digest {
		return fmt.Errorf("legacy workspace RoE changed before approval")
	}
	raw, err := legacyRoeBytes(workspacePath)
	if err != nil {
		return err
	}
	if fmt.Sprintf("%x", sha256.Sum256(raw)) != digest {
		return fmt.Errorf("legacy workspace RoE changed before approval")
	}
	return writeTrustedRoe(home, slug, raw, false)
}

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

// The application home is host-owned. Validate each child before descending.
// Never change permissions through a pathname that might point elsewhere.
func ensurePolicyDirs(home, slug string, approvals bool) error {
	if err := validateTrustedSlug(slug); err != nil {
		return err
	}
	if err := os.MkdirAll(home, 0700); err != nil {
		return err
	}
	parent, err := os.OpenRoot(home)
	if err != nil {
		return err
	}
	defer parent.Close()
	names := []string{filepath.Base(TrustedStateRoot(home)), slug}
	if approvals {
		names = append(names, "approvals")
	}
	for _, name := range names {
		if err := parent.Mkdir(name, 0700); err != nil && !errors.Is(err, os.ErrExist) {
			return err
		}
		info, err := parent.Lstat(name)
		if err != nil {
			return err
		}
		if !info.IsDir() || info.Mode()&os.ModeSymlink != 0 {
			return fmt.Errorf("invalid trusted directory: %s", name)
		}
		child, err := parent.OpenRoot(name)
		if err != nil {
			return err
		}
		defer child.Close()
		f, err := child.Open(".")
		if err != nil {
			return err
		}
		defer f.Close()
		actual, err := f.Stat()
		if err != nil {
			return err
		}
		if !os.SameFile(info, actual) {
			return fmt.Errorf("trusted directory changed: %s", name)
		}
		// Windows uses inherited ACLs. Chmod cannot make those private.
		if runtime.GOOS != "windows" && actual.Mode().Perm() != 0700 {
			if err := f.Chmod(0700); err != nil {
				return err
			}
		}
		parent = child
	}
	return nil
}

func ensureTrustedApprovalsDir(home, slug string) error {
	return ensurePolicyDirs(home, slug, true)
}

// MarkTrustedStarted records the scope lock outside the sandbox-writable
// workspace so deleting plan/.started from the sandbox cannot reopen draft
// scope editing.
func MarkTrustedStarted(home, slug string) error {
	if err := ensurePolicyDirs(home, slug, false); err != nil {
		return err
	}
	destination := trustedStartedPath(home, slug)
	if info, err := os.Lstat(destination); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("trusted scope lock is not a regular file: %s", destination)
		}
		return nil
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return writeRegularFileAtomic(destination, []byte(time.Now().UTC().Format(time.RFC3339)+"\n"), 0o600)
}

// TrustedStarted reports whether the trusted scope lock exists.
func TrustedStarted(home, slug string) bool {
	_, err := os.Lstat(trustedStartedPath(home, slug))
	if err != nil {
		// Missing is the only draft state. An inaccessible trusted lock must
		// never reopen scope editing.
		return !errors.Is(err, os.ErrNotExist)
	}
	// Even an invalid existing lock closes editing; MarkTrustedStarted
	// reports it as an error before services start.
	return true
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
	if len(raw) > maxRoeBytes {
		return fmt.Errorf("RoE exceeds the 1 MiB limit")
	}
	if err := ensurePolicyDirs(home, slug, false); err != nil {
		return err
	}
	destination := trustedRoePath(home, slug)
	if info, err := os.Lstat(destination); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("trusted RoE path is not a regular file: %s", destination)
		}
		if !overwrite {
			existing, err := readTrustedRoe(destination)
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
		existing, readErr := readTrustedRoe(destination)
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
	// The sandbox can replace plan after a path check. Keep directory handles
	// fixed through the final rename so it cannot redirect a host write into
	// another directory (including the trusted authorization root).
	parentPath := filepath.Dir(workspacePath)
	if err := os.MkdirAll(parentPath, 0o700); err != nil {
		return err
	}
	parent, err := os.OpenRoot(parentPath)
	if err != nil {
		return err
	}
	defer parent.Close()
	name := filepath.Base(workspacePath)
	if err := parent.Mkdir(name, 0o700); err != nil && !errors.Is(err, os.ErrExist) {
		return err
	}
	workspaceInfo, err := parent.Lstat(name)
	if err != nil {
		return err
	}
	if workspaceInfo.Mode()&os.ModeSymlink != 0 || !workspaceInfo.IsDir() {
		return fmt.Errorf("workspace path is not a real directory: %s", workspacePath)
	}
	workspace, err := parent.OpenRoot(name)
	if err != nil {
		return err
	}
	defer workspace.Close()
	openedWorkspace, err := workspace.Stat(".")
	if err != nil || !os.SameFile(workspaceInfo, openedWorkspace) {
		return fmt.Errorf("workspace path changed while opening: %s", workspacePath)
	}
	if err := workspace.Mkdir("plan", 0o700); err != nil && !errors.Is(err, os.ErrExist) {
		return err
	}
	planInfo, err := workspace.Lstat("plan")
	if err != nil {
		return err
	}
	if planInfo.Mode()&os.ModeSymlink != 0 || !planInfo.IsDir() {
		return fmt.Errorf("plan path is not a real directory: %s", filepath.Join(workspacePath, "plan"))
	}
	plan, err := workspace.OpenRoot("plan")
	if err != nil {
		return err
	}
	defer plan.Close()
	openedPlan, err := plan.Stat(".")
	if err != nil || !os.SameFile(planInfo, openedPlan) {
		return fmt.Errorf("plan path changed while opening: %s", filepath.Join(workspacePath, "plan"))
	}
	if info, err := plan.Lstat("roe.json"); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("plan/roe.json is not a regular file: %s", filepath.Join(workspacePath, "plan", "roe.json"))
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	var nonce [16]byte
	if _, err := rand.Read(nonce[:]); err != nil {
		return err
	}
	tempName := fmt.Sprintf(".roe-%x", nonce)
	temp, err := plan.OpenFile(tempName, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer plan.Remove(tempName)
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
	return plan.Rename(tempName, "roe.json")
}

// SyncTrustedRoe makes the trusted copy authoritative before runtime startup.
// A legacy engagement with only a workspace copy requires explicit operator
// approval before this call. If the trusted copy exists and the workspace copy
// is missing or differs, it is restored from trusted bytes (never the reverse).
func SyncTrustedRoe(home, slug, workspacePath string) error {
	if err := validateTrustedSlug(slug); err != nil {
		return err
	}
	// Create this bind source as the launcher user before Compose mounts it into
	// the otherwise read-only trusted root. Docker must not create it as root.
	if err := ensureTrustedApprovalsDir(home, slug); err != nil {
		return err
	}
	trusted := trustedRoePath(home, slug)
	workspaceRoe := filepath.Join(workspacePath, "plan", "roe.json")
	if info, err := os.Lstat(trusted); err == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return fmt.Errorf("trusted RoE path is not a regular file: %s", trusted)
		}
		trustedBytes, err := readTrustedRoe(trusted)
		if err != nil {
			return err
		}
		workspaceBytes, readErr := legacyRoeBytes(workspacePath)
		if readErr != nil {
			return readErr
		}
		if workspaceBytes != nil && bytes.Equal(workspaceBytes, trustedBytes) {
			return nil
		}
		return writeWorkspaceRoe(workspacePath, trustedBytes)
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	workspaceBytes, err := legacyRoeBytes(workspacePath)
	if err != nil {
		return err
	}
	if workspaceBytes == nil {
		return nil
	}
	return fmt.Errorf("legacy workspace RoE requires explicit operator approval: %s", workspaceRoe)
}
