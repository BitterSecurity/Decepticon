//go:build !linux && !darwin

package migrate

import (
	"os"
	"path/filepath"
)

// Windows and other hosts keep a static path check. A concurrent parent
// replacement guarantee requires platform-specific directory handles.
func hasOptOutMarker(home string) bool {
	directory := filepath.Join(home, "telemetry")
	metadata, err := os.Lstat(directory)
	if err != nil {
		return !os.IsNotExist(err)
	}
	if !metadata.IsDir() {
		return true
	}
	_, err = os.Lstat(filepath.Join(directory, "opt_out"))
	return !os.IsNotExist(err)
}
