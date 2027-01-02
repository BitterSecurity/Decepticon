package updater

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
)

// Availability is the result of a release check for an installed version.
type Availability struct {
	// Release is the newest release that may be installed over the current
	// one. It is nil when the channel has no release of the installed major.
	Release *Release
	// NewerMajor is set when the channel is already on a later major version.
	// RELEASE.md reserves majors for incompatible upgrades, so it is announced
	// but never installed in place.
	NewerMajor *Release
}

// FindUpdate resolves the release the channel offers to an installed version.
// It changes nothing on disk.
func FindUpdate(current string, ch Channel) (Availability, error) {
	newest, err := FetchRelease(ch)
	if err != nil {
		return Availability{}, err
	}
	if !isLaterMajor(current, newest.TagName) {
		return Availability{Release: newest}, nil
	}
	releases, err := listReleases()
	if err != nil {
		return Availability{}, err
	}
	sameMajor := releases[:0]
	for _, r := range releases {
		if major(r.TagName) == major(current) {
			sameMajor = append(sameMajor, r)
		}
	}
	soak := stableSoak
	if ch == ChannelLatest {
		soak = 0
	}
	return Availability{Release: pickSoakedStable(sameMajor, nowFn(), soak), NewerMajor: newest}, nil
}

// HasUpdate reports whether Release is newer than the installed version.
func (a Availability) HasUpdate(current string) bool {
	return a.Release != nil && CompareVersions(current, a.Release.TagName)
}

// major returns the major component of a version, without its "v" prefix.
func major(version string) string {
	base, _, _ := strings.Cut(strings.TrimPrefix(version, "v"), ".")
	return base
}

func isLaterMajor(current, candidate string) bool {
	return major(current) != major(candidate) && CompareVersions(current, candidate)
}

// ReleaseNotesURL is the public page for a release tag.
func ReleaseNotesURL(tag string) string {
	return "https://github.com/" + Repo + "/releases/tag/" + tag
}

// AnnounceNewerMajor tells the user about a major version that this
// installation will not install over itself.
func AnnounceNewerMajor(release *Release) {
	ui.Info(release.TagName + " is available, but it is a new major version and is not installed over this one.")
	ui.DimText("Read how to move to it: " + ReleaseNotesURL(release.TagName))
}

// snapshotConfig records the synced configuration files so a failed update
// can put them back. Files that did not exist are removed again on restore.
func snapshotConfig() (restore func() error, err error) {
	home := config.DecepticonHome()
	saved := map[string][]byte{}
	for _, name := range syncedConfigFiles {
		path := filepath.Join(home, filepath.FromSlash(name))
		data, err := os.ReadFile(path)
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			return nil, fmt.Errorf("save current %s: %w", name, err)
		}
		saved[path] = data
	}
	return func() error {
		var failures []error
		for path, data := range saved {
			if data == nil {
				if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
					failures = append(failures, err)
				}
				continue
			}
			tmp := path + ".tmp"
			if err := os.WriteFile(tmp, data, 0o600); err != nil {
				failures = append(failures, err)
				continue
			}
			if err := os.Rename(tmp, path); err != nil {
				os.Remove(tmp)
				failures = append(failures, err)
			}
		}
		return errors.Join(failures...)
	}, nil
}
