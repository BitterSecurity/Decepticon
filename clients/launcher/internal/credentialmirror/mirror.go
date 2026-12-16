// Package credentialmirror publishes selected host CLI credentials into a
// private directory that can be bind-mounted without pinning a source inode.
package credentialmirror

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
)

const directoryName = "credential-mirror"

type Selection struct {
	Version int    `json:"version"`
	Claude  string `json:"claude,omitempty"`
	Codex   string `json:"codex,omitempty"`
}

type envelope struct {
	Version   int             `json:"version"`
	Digest    string          `json:"digest,omitempty"`
	Payload   json.RawMessage `json:"payload,omitempty"`
	Missing   bool            `json:"missing,omitempty"`
	CheckedAt time.Time       `json:"checked_at"`
}

func Root(home string) string {
	stack := infracontrol.StackName()
	if stack == "" {
		stack = "default"
	}
	return filepath.Join(home, directoryName, stack)
}
func SourceDir(home, provider string) string {
	return filepath.Join(Root(home), provider, "source")
}
func OverlayDir(home, provider string) string {
	return filepath.Join(Root(home), provider, "overlay")
}
func selectionPath(home string) string { return filepath.Join(Root(home), "selection.json") }

// Prepare records only explicitly selected regular files. It creates the
// private mount directories before Compose can create them as root.
func Prepare(home, claude, codex string) error {
	for _, provider := range []string{"claude", "codex"} {
		for _, dir := range []string{SourceDir(home, provider), OverlayDir(home, provider)} {
			if err := os.MkdirAll(dir, 0o700); err != nil {
				return fmt.Errorf("prepare credential mirror: %w", err)
			}
			if err := os.Chmod(dir, 0o700); err != nil {
				return fmt.Errorf("protect credential mirror: %w", err)
			}
		}
	}
	for _, path := range []string{claude, codex} {
		if path == "" {
			continue
		}
		if !filepath.IsAbs(path) {
			return errors.New("selected credential path must be absolute")
		}
		info, err := os.Lstat(path)
		if err != nil || !info.Mode().IsRegular() {
			return errors.New("selected credential must be an existing regular file")
		}
	}
	selection := Selection{Version: 1, Claude: claude, Codex: codex}
	if err := writeJSON(selectionPath(home), selection); err != nil {
		return err
	}
	return Sync(home)
}

// Sync reopens selected paths each time, so an atomic host CLI replacement is
// reflected in the running container. No credential data is written to logs.
func Sync(home string) error {
	body, err := os.ReadFile(selectionPath(home))
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return fmt.Errorf("read credential selection: %w", err)
	}
	var selection Selection
	if err := json.Unmarshal(body, &selection); err != nil || selection.Version != 1 {
		return errors.New("invalid credential selection")
	}
	var syncErrors []error
	for _, provider := range []struct{ name, path string }{{"claude", selection.Claude}, {"codex", selection.Codex}} {
		if err := syncOne(home, provider.name, provider.path); err != nil {
			syncErrors = append(syncErrors, fmt.Errorf("sync %s credential mirror: %w", provider.name, err))
		}
	}
	return errors.Join(syncErrors...)
}

// WaitForHeartbeat proves that the running host daemon, rather than only this
// launcher's initial snapshot, is maintaining the selected source. An older
// daemon version cannot silently leave the proxy with a stale copy.
func WaitForHeartbeat(home, provider string, timeout time.Duration) error {
	path := filepath.Join(SourceDir(home, provider), "current.json")
	initial, err := readHeartbeat(path)
	if err != nil {
		return err
	}
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		time.Sleep(200 * time.Millisecond)
		current, err := readHeartbeat(path)
		if err != nil {
			return err
		}
		if current.After(initial) {
			return nil
		}
	}
	return errors.New("credential mirror host daemon did not publish a heartbeat; restart infracontrol")
}

func readHeartbeat(path string) (time.Time, error) {
	body, err := os.ReadFile(path)
	if err != nil {
		return time.Time{}, err
	}
	var env envelope
	if err := json.Unmarshal(body, &env); err != nil || env.Version != 1 || env.CheckedAt.IsZero() {
		return time.Time{}, errors.New("invalid credential mirror heartbeat")
	}
	return env.CheckedAt, nil
}

func syncOne(home, provider, path string) error {
	env := envelope{Version: 1, CheckedAt: time.Now().UTC(), Missing: true}
	statePath := filepath.Join(SourceDir(home, provider), "current.json")
	reject := func(message string) error {
		if err := writeJSON(statePath, env); err != nil {
			return err
		}
		return errors.New(message)
	}
	if path != "" {
		before, err := os.Lstat(path)
		if errors.Is(err, os.ErrNotExist) {
			return writeJSON(statePath, env)
		}
		if err != nil || !before.Mode().IsRegular() {
			return reject("selected credential path is not a regular file")
		}
		file, err := os.Open(path)
		if err == nil {
			defer file.Close()
			info, statErr := file.Stat()
			after, pathErr := os.Lstat(path)
			if statErr != nil || pathErr != nil || !after.Mode().IsRegular() || !os.SameFile(info, after) || !info.Mode().IsRegular() {
				return reject("selected credential is not a regular file")
			}
			payload, readErr := io.ReadAll(io.LimitReader(file, 1<<20+1))
			if readErr != nil || len(payload) > 1<<20 {
				return reject("cannot read selected credential")
			}
			if !json.Valid(payload) {
				return reject("selected credential is not valid JSON")
			}
			hash := sha256.Sum256(payload)
			env.Digest = hex.EncodeToString(hash[:])
			env.Payload = payload
			env.Missing = false
		} else if !errors.Is(err, os.ErrNotExist) {
			return reject("cannot open selected credential")
		}
	}
	return writeJSON(statePath, env)
}

func writeJSON(path string, value any) error {
	body, err := json.Marshal(value)
	if err != nil {
		return err
	}
	dir := filepath.Dir(path)
	file, err := os.CreateTemp(dir, ".credential-*")
	if err != nil {
		return fmt.Errorf("create credential state: %w", err)
	}
	defer os.Remove(file.Name())
	if err := file.Chmod(0o600); err != nil {
		file.Close()
		return err
	}
	if _, err := file.Write(body); err != nil {
		file.Close()
		return err
	}
	if err := file.Sync(); err != nil {
		file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	if err := os.Rename(file.Name(), path); err != nil {
		return fmt.Errorf("publish credential state: %w", err)
	}
	if runtime.GOOS == "windows" {
		// Windows does not expose a portable directory fsync. The next
		// launcher start republishes the selected host file if needed.
		return nil
	}
	if dirHandle, err := os.Open(dir); err == nil {
		defer dirHandle.Close()
		if err := dirHandle.Sync(); err != nil {
			return fmt.Errorf("sync credential state directory: %w", err)
		}
	} else {
		return fmt.Errorf("open credential state directory: %w", err)
	}
	return nil
}
