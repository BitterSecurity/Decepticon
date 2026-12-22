package updater

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

const configDownloadLimit = 4 << 20

// RecoverReleaseConfig restores only missing files from the installed release,
// without following the update channel or overwriting operator configuration.
func RecoverReleaseConfig(ctx context.Context, version string) error {
	return recoverReleaseConfig(ctx, config.DecepticonHome(), displayVersion(version), APIBaseURL, RawBaseURL)
}

func recoverReleaseConfig(ctx context.Context, home, tag, apiBase, rawBase string) error {
	var missing []string
	for _, name := range []string{"config/litellm.yaml", "docker-compose.yml"} {
		if _, err := os.Lstat(filepath.Join(home, name)); errors.Is(err, os.ErrNotExist) {
			missing = append(missing, name)
		} else if err != nil {
			return fmt.Errorf("inspect %s: %w", name, err)
		}
	}
	if len(missing) == 0 {
		return nil
	}

	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	client := &http.Client{Timeout: 10 * time.Second}
	open := func(address string) (io.ReadCloser, error) {
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, address, nil)
		if err != nil {
			return nil, err
		}
		response, err := client.Do(req)
		if err != nil {
			return nil, err
		}
		if response.StatusCode != http.StatusOK {
			response.Body.Close()
			return nil, fmt.Errorf("HTTP %d", response.StatusCode)
		}
		return response.Body, nil
	}
	body, err := open(apiBase + "/releases/tags/" + url.PathEscape(tag))
	if err != nil {
		return fmt.Errorf("fetch installed release %s: %w", tag, err)
	}
	var release Release
	err = json.NewDecoder(io.LimitReader(body, configDownloadLimit)).Decode(&release)
	body.Close()
	if err != nil {
		return fmt.Errorf("decode installed release %s: %w", tag, err)
	}
	manifestURL := assetURL(&release, ConfigManifestAsset)
	if release.TagName != tag || release.Draft || manifestURL == "" {
		return fmt.Errorf("no published configuration manifest for installed release %s", tag)
	}
	body, err = open(manifestURL)
	if err != nil {
		return fmt.Errorf("fetch %s: %w", ConfigManifestAsset, err)
	}
	manifestReader := &io.LimitedReader{R: body, N: configDownloadLimit + 1}
	manifest, err := parseChecksumManifest(manifestReader)
	body.Close()
	if err != nil {
		return fmt.Errorf("read %s: %w", ConfigManifestAsset, err)
	}
	if manifestReader.N <= 0 {
		return fmt.Errorf("%s exceeds the download limit", ConfigManifestAsset)
	}

	type stagedFile struct{ temp, target string }
	staged := make([]stagedFile, 0, len(missing))
	for _, name := range missing {
		target := filepath.Join(home, name)
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return err
		}
		stage, err := os.CreateTemp(filepath.Dir(target), ".release-config-*")
		if err != nil {
			return err
		}
		defer os.Remove(stage.Name())
		body, err = open(rawBase + "/" + url.PathEscape(tag) + "/" + name)
		if err != nil {
			stage.Close()
			return fmt.Errorf("download %s: %w", name, err)
		}
		written, copyErr := io.Copy(stage, io.LimitReader(body, configDownloadLimit+1))
		body.Close()
		closeErr := stage.Close()
		if err := errors.Join(copyErr, closeErr); err != nil {
			return fmt.Errorf("stage %s: %w", name, err)
		}
		if written > configDownloadLimit {
			return fmt.Errorf("%s exceeds the download limit", name)
		}
		if err := verifyAgainstManifest(stage.Name(), name, manifest); err != nil {
			return err
		}
		staged = append(staged, stagedFile{stage.Name(), target})
	}
	for _, file := range staged {
		if err := os.Link(file.temp, file.target); err != nil {
			return fmt.Errorf("restore missing configuration without overwriting existing files: %w", err)
		}
	}
	return nil
}
