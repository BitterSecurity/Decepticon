//go:build windows

package migrate

// Windows has no documented parent-directory fsync equivalent for this
// same-volume rename. The staged file is synced before os.Rename; power-loss
// survival of the replacement name remains an unqualified platform limit.
func syncAckParentDirectory(string) error { return nil }
