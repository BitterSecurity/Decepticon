package engagement

import (
	"fmt"
	"os"
	"path/filepath"
)

// The old launcher must not start a work owned by the trusted desktop store.
// A workspace marker alone is mutable by an agent, so also inspect protected state.
func RejectManagedWork(home, slug, workspace string) error {
	if slug == "" || slug == "." || slug == ".." || filepath.Base(slug) != slug {
		return fmt.Errorf("invalid engagement identity")
	}
	paths := []string{
		filepath.Join(home, "state"),
		filepath.Join(home, "state", "engagements"),
		filepath.Join(home, "state", "engagements", slug),
		filepath.Join(workspace, ".decepticon-work.json"),
	}
	for index, path := range paths {
		info, err := os.Lstat(path)
		if err == nil {
			if index >= 2 || !info.IsDir() {
				return fmt.Errorf("desktop-managed or ambiguous work %q must be opened in the desktop app", slug)
			}
			continue
		}
		if !os.IsNotExist(err) {
			return fmt.Errorf("inspect desktop work boundary: %w", err)
		}
	}
	return nil
}
