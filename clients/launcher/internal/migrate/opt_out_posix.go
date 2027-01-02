//go:build linux || darwin

package migrate

import "golang.org/x/sys/unix"

// hasOptOutMarker mirrors the product's persistent refusal marker. A missing
// marker is the only state that permits a reconsent prompt. The configured
// home, including an existing home symlink, is fixed when opened; the marker
// lookup stays relative to the held telemetry directory after that.
func hasOptOutMarker(home string) bool {
	flags := unix.O_RDONLY | unix.O_DIRECTORY | unix.O_CLOEXEC
	homeFD, err := unix.Open(home, flags, 0)
	if err != nil {
		return err != unix.ENOENT
	}
	defer unix.Close(homeFD)
	directoryFD, err := unix.Openat(homeFD, "telemetry", flags|unix.O_NOFOLLOW|unix.O_NONBLOCK, 0)
	if err != nil {
		return err != unix.ENOENT
	}
	defer unix.Close(directoryFD)
	return markerExistsAt(directoryFD)
}

func markerExistsAt(directoryFD int) bool {
	var metadata unix.Stat_t
	err := unix.Fstatat(directoryFD, "opt_out", &metadata, unix.AT_SYMLINK_NOFOLLOW)
	return err != unix.ENOENT
}
