package cmd

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/updater"
)

// Only the child process changes launcher globals. All HTTP goes to an owned
// loopback fixture; unexpected destinations fail rather than reaching GitHub.
type updateFixtureTransport struct {
	base      *url.URL
	transport http.RoundTripper
}

func (tr updateFixtureTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	if req.URL.Host == "raw.githubusercontent.com" {
		req = req.Clone(req.Context())
		u := *req.URL
		u.Scheme, u.Host = tr.base.Scheme, tr.base.Host
		u.Path = "/raw" + u.Path
		req.URL = &u
	} else if req.URL.Host != tr.base.Host {
		return nil, fmt.Errorf("unexpected update destination: %s", req.URL.Host)
	}
	return tr.transport.RoundTrip(req)
}

func TestUpdateCommandProcess(t *testing.T) {
	base := os.Getenv("DECEPTICON_UPDATE_TEST_URL")
	if base == "" {
		return
	}
	u, err := url.Parse(base)
	if err != nil {
		t.Fatal(err)
	}
	http.DefaultTransport = updateFixtureTransport{base: u, transport: &http.Transport{Proxy: nil}}
	updater.APIBaseURL = base + "/api"
	version = os.Getenv("DECEPTICON_UPDATE_TEST_VERSION")
	args := []string{"update"}
	if os.Getenv("DECEPTICON_UPDATE_TEST_FORCE") == "true" {
		args = append(args, "--force")
	}
	args = append(args, strings.Fields(os.Getenv("DECEPTICON_UPDATE_TEST_ARGS"))...)
	rootCmd.SetArgs(args)
	Execute()
}

// A v2 installation must not be replaced by v3: the release check and the
// update itself may only announce the new major version.
func TestUpdateCommandNeverCrossesMajorVersion(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		newest := updater.Release{TagName: "v3.0.0", PublishedAt: "2026-01-02T00:00:00Z"}
		switch r.URL.Path {
		case "/api/releases/latest":
			_ = json.NewEncoder(w).Encode(newest)
		case "/api/releases":
			_ = json.NewEncoder(w).Encode([]updater.Release{newest, {TagName: "v2.2.2", PublishedAt: "2026-01-01T00:00:00Z"}})
		default:
			t.Errorf("unexpected download: %s", r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	defer server.Close()
	for _, tc := range []struct{ name, installed, args, want, reject string }{
		{"update", "2.2.2", "", "Already up to date (2.2.2)", "Update complete"},
		{"check", "2.2.2", "--check", "v3.0.0 is available, but it is a new major version", "Update available"},
		{"check finds a patch", "2.2.1", "--check", "Update available: 2.2.1 → v2.2.2", "Update complete"},
		{"check json", "2.2.1", "--check --json", `{"channel":"latest","current":"2.2.1","update_available":true,"latest":"v2.2.2","newer_major":"v3.0.0"}`, "Checking"},
		{"json needs check", "2.2.1", "--json", "--json requires --check", "update_available"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			child := exec.Command(os.Args[0], "-test.run=^TestUpdateCommandProcess$")
			child.Env = append(os.Environ(), "DECEPTICON_HOME="+home, "NO_COLOR=1",
				"DECEPTICON_UPDATE_TEST_URL="+server.URL,
				"DECEPTICON_UPDATE_TEST_VERSION="+tc.installed,
				"DECEPTICON_UPDATE_TEST_ARGS="+tc.args)
			out, err := child.CombinedOutput()
			if wantFailure := tc.name == "json needs check"; (err != nil) != wantFailure {
				t.Fatalf("exit: %v\n%s", err, out)
			}
			if !strings.Contains(string(out), tc.want) || strings.Contains(string(out), tc.reject) {
				t.Fatalf("output, wanted %q without %q:\n%s", tc.want, tc.reject, out)
			}
			if files, err := os.ReadDir(home); err != nil || len(files) != 0 {
				t.Fatalf("installation changed: %v, %v", files, err)
			}
		})
	}
}

func TestUpdateCommandBoundary(t *testing.T) {
	// These names are intentionally independent of the updater's naming helper
	// and pin the .exe assets actually published for Windows.
	assetNames := map[string]string{
		"windows/amd64": "decepticon-windows-amd64.exe",
		"windows/arm64": "decepticon-windows-arm64.exe",
		"linux/amd64":   "decepticon-linux-amd64",
		"linux/arm64":   "decepticon-linux-arm64",
		"darwin/amd64":  "decepticon-darwin-amd64",
		"darwin/arm64":  "decepticon-darwin-arm64",
	}
	assetName, ok := assetNames[runtime.GOOS+"/"+runtime.GOARCH]
	if !ok {
		t.Skip("no published launcher asset for this platform")
	}
	const compose = "services: {}\n"
	const models = "model_list: []\n"
	const payload = "MZowned-update-fixture\n"
	for _, tc := range []struct {
		name, failure, wantError       string
		force, current, install, older bool
	}{
		{name: "config_failure", failure: "config", wantError: "config sync"},
		{name: "pull_failure", failure: "pull", wantError: "image pull"},
		{name: "binary_failure", failure: "binary", wantError: "binary update"},
		{name: "checksum_failure", failure: "checksum", wantError: "checksum mismatch"},
		{name: "force_upgrade_failure", force: true, failure: "binary", wantError: "binary update"},
		{name: "force_config_failure", force: true, current: true, failure: "config", wantError: "config sync"},
		{name: "force_pull_failure", force: true, current: true, failure: "pull", wantError: "image pull"},
		{name: "force_refresh", force: true, current: true},
		{name: "force_older_release", force: true, older: true, wantError: "older than"},
		{name: "already_current", current: true},
		{name: "install_and_stamp", install: true},
		{name: "stamp_failure_restores_previous_binary", install: true, failure: "stamp", wantError: "binary restored after version stamp failure"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			initialVersion := "9.9.8"
			if tc.current {
				initialVersion = "9.9.9"
			}
			if tc.older {
				initialVersion = "3.0.0-rc.1"
			}
			releaseTag := "v9.9.9"
			if tc.older {
				releaseTag = "v2.2.2"
			}
			stamp := filepath.Join(home, ".version")
			if tc.failure == "stamp" {
				if err := os.Mkdir(stamp, 0o755); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(filepath.Join(stamp, "user-file"), []byte("keep"), 0o600); err != nil {
					t.Fatal(err)
				}
			} else if err := os.WriteFile(stamp, []byte(initialVersion), 0o644); err != nil {
				t.Fatal(err)
			}
			const fixtureEnv = "OPERATOR_SETTING=keep-me\nBHCE_POSTGRES_PASSWORD=owned-fixture-value\nBHCE_NEO4J_PASSWORD=owned-fixture-value\nBHCE_DEFAULT_ADMIN_PASSWORD=owned-fixture-value\nBHCE_JWT_SIGNING_KEY=owned-fixture-value\n"
			envPath := filepath.Join(home, ".env")
			if err := os.WriteFile(envPath, []byte(fixtureEnv), 0o600); err != nil {
				t.Fatal(err)
			}
			data := filepath.Join(home, "operator-data")
			if err := os.WriteFile(data, []byte("keep me"), 0o600); err != nil {
				t.Fatal(err)
			}
			failedUpgrade := tc.wantError != "" && !tc.current && !tc.older
			if tc.older || failedUpgrade {
				for _, name := range []string{"docker-compose.yml", "config/litellm.yaml"} {
					path := filepath.Join(home, name)
					if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
						t.Fatal(err)
					}
					if err := os.WriteFile(path, []byte("keep previous config"), 0o600); err != nil {
						t.Fatal(err)
					}
				}
			}
			binDir := t.TempDir()
			calls := filepath.Join(home, "runtime-calls")
			dockerName := "docker"
			script := "#!/bin/sh\nprintf '%s version=%s\\n' \"$*\" \"$DECEPTICON_VERSION\" >> \"$DECEPTICON_UPDATE_TEST_CALLS\"\ncase \"$*\" in\n  *pull*) exit "
			pullExit := "0"
			if tc.failure == "pull" {
				pullExit = "23"
			}
			script += pullExit + " ;;\nesac\nexit 0\n"
			if runtime.GOOS == "windows" {
				dockerName = "docker.cmd"
				script = "@echo off\r\necho %* version=%DECEPTICON_VERSION%>>\"%DECEPTICON_UPDATE_TEST_CALLS%\"\r\nfor %%a in (%*) do if \"%%a\"==\"pull\" exit /b " + pullExit + "\r\nexit /b 0\r\n"
			}
			if err := os.WriteFile(filepath.Join(binDir, dockerName), []byte(script), 0o755); err != nil {
				t.Fatal(err)
			}
			var configRequests, binaryRequests atomic.Int32
			var base string
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				switch {
				case r.URL.Path == "/api/releases/latest":
					_ = json.NewEncoder(w).Encode(updater.Release{TagName: releaseTag, Assets: []updater.Asset{
						{Name: assetName, BrowserDownloadURL: base + "/binary"},
						{Name: updater.BinaryChecksumsAsset, BrowserDownloadURL: base + "/binary-checksums"},
						{Name: updater.ConfigManifestAsset, BrowserDownloadURL: base + "/config-checksums"},
					}})
				case r.URL.Path == "/config-checksums":
					configRequests.Add(1)
					if tc.failure == "config" {
						http.Error(w, "fixture config failure", http.StatusServiceUnavailable)
						return
					}
					fmt.Fprintf(w, "%x  docker-compose.yml\n%x  config/litellm.yaml\n", sha256.Sum256([]byte(compose)), sha256.Sum256([]byte(models)))
				case strings.HasPrefix(r.URL.Path, "/raw/") && strings.HasSuffix(r.URL.Path, "/docker-compose.yml"):
					fmt.Fprint(w, compose)
				case strings.HasPrefix(r.URL.Path, "/raw/") && strings.HasSuffix(r.URL.Path, "/config/litellm.yaml"):
					fmt.Fprint(w, models)
				case r.URL.Path == "/binary":
					binaryRequests.Add(1)
					if !tc.install && tc.failure != "checksum" {
						http.Error(w, "fixture binary failure", http.StatusServiceUnavailable)
						return
					}
					fmt.Fprint(w, payload)
				case r.URL.Path == "/binary-checksums":
					body := payload
					if tc.failure == "checksum" {
						body = "different binary"
					}
					fmt.Fprintf(w, "%x  %s\n", sha256.Sum256([]byte(body)), assetName)
				default:
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			base = server.URL

			executable := os.Args[0]
			isolatedBinary := tc.install || tc.failure == "checksum"
			if isolatedBinary {
				// The child really updates its running executable, never the
				// test runner or a user installation. On Windows this exercises
				// moving a loaded image to .old before installing the .exe asset.
				executable = filepath.Join(binDir, "launcher.exe")
				copyUpdateTestExecutable(t, executable)
			}
			var previousBinaryHash [32]byte
			if tc.failure == "stamp" {
				previousBinary, err := os.ReadFile(executable)
				if err != nil {
					t.Fatal(err)
				}
				previousBinaryHash = sha256.Sum256(previousBinary)
			}
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			child := exec.CommandContext(ctx, executable, "-test.run=^TestUpdateCommandProcess$")
			child.Env = append(os.Environ(),
				"DECEPTICON_HOME="+home,
				"PATH="+binDir,
				"DECEPTICON_CONTAINER_RUNTIME=docker",
				"DECEPTICON_LITELLM_USER=10001:10001",
				"DECEPTICON_STACK_NAME=",
				"DECEPTICON_COMPOSE_PROJECT=",
				"DECEPTICON_OPSCONTROL_SOCK_HOST=",
				"DECEPTICON_UPDATE_TEST_URL="+base,
				"DECEPTICON_UPDATE_TEST_VERSION="+initialVersion,
				fmt.Sprintf("DECEPTICON_UPDATE_TEST_FORCE=%t", tc.force),
				"DECEPTICON_UPDATE_TEST_CALLS="+calls,
				"NO_COLOR=1",
			)
			out, err := child.CombinedOutput()
			if ctx.Err() != nil {
				t.Fatalf("update subprocess timed out: %v\n%s", ctx.Err(), out)
			}
			if tc.wantError != "" {
				if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != 1 {
					t.Fatalf("expected CLI exit 1, got %v\n%s", err, out)
				}
				if !strings.Contains(string(out), tc.wantError) || strings.Contains(string(out), "Update complete") {
					t.Fatalf("untruthful failure output, wanted %q and no completion:\n%s", tc.wantError, out)
				}
			} else if err != nil {
				t.Fatalf("update failed: %v\n%s", err, out)
			} else if tc.current && !tc.force {
				if !strings.Contains(string(out), "Already up to date") || configRequests.Load() != 0 {
					t.Fatalf("no-update path performed refresh or missed notice:\n%s", out)
				}
			} else if !strings.Contains(string(out), "Update complete") {
				t.Fatalf("successful update missed completion:\n%s", out)
			}
			if tc.failure == "config" || tc.failure == "pull" || tc.current || tc.older {
				if binaryRequests.Load() != 0 {
					t.Fatalf("binary downloaded despite failed prerequisite or refresh-only run")
				}
			}
			runtimeCalls, readErr := os.ReadFile(calls)
			if tc.failure == "config" || (tc.current && !tc.force) || tc.older {
				if !os.IsNotExist(readErr) {
					t.Fatalf("runtime invoked before config success: %s, %v", runtimeCalls, readErr)
				}
			} else if readErr != nil || !strings.Contains(string(runtimeCalls), "pull version=9.9.9") {
				t.Fatalf("target images not pulled: %s, %v\n%s", runtimeCalls, readErr, out)
			}
			if tc.failure != "stamp" {
				wantStamp := initialVersion
				if tc.install {
					wantStamp = "9.9.9"
				}
				got, err := os.ReadFile(stamp)
				if err != nil || string(got) != wantStamp {
					t.Fatalf("version stamp = %q, want %q: %v", got, wantStamp, err)
				}
			}
			if tc.failure == "checksum" {
				info, err := os.Stat(executable)
				if err != nil || info.Size() <= int64(len(payload)) {
					t.Fatalf("checksum failure replaced original executable: %v", err)
				}
				if _, err := os.Stat(executable + ".old"); !os.IsNotExist(err) {
					t.Fatalf("checksum failure moved original executable: %v", err)
				}
			}
			if tc.failure == "stamp" {
				if strings.Contains(string(out), "Binary updated to") {
					t.Fatalf("failed marker commit announced a completed binary update:\n%s", out)
				}
				if got, err := os.ReadFile(filepath.Join(stamp, "user-file")); err != nil || string(got) != "keep" {
					t.Fatalf("previous stamp directory changed: %q, %v", got, err)
				}
				got, err := os.ReadFile(executable)
				if err != nil || sha256.Sum256(got) != previousBinaryHash {
					t.Fatalf("previous executable not restored after stamp failure: %v", err)
				}
				backups, err := filepath.Glob(filepath.Join(binDir, ".decepticon.rollback-*"))
				if err != nil || len(backups) != 0 {
					t.Fatalf("rollback backups left after successful restore: %v, %v", backups, err)
				}
			}
			if isolatedBinary {
				if _, err := os.Stat(executable + ".tmp"); !os.IsNotExist(err) {
					t.Fatalf("temporary binary left after update: %v", err)
				}
			}
			if tc.install && tc.failure != "stamp" {
				got, err := os.ReadFile(executable)
				if err != nil || string(got) != payload {
					t.Fatalf("binary not replaced: %v", err)
				}
				if runtime.GOOS == "windows" {
					info, err := os.Stat(executable + ".old")
					if err != nil || info.Size() <= int64(len(payload)) {
						t.Fatalf("running Windows image not backed up: %v", err)
					}
				}
			}
			if got, err := os.ReadFile(envPath); err != nil || string(got) != fixtureEnv {
				t.Fatalf("operator environment changed: %q, %v", got, err)
			}
			if got, err := os.ReadFile(data); err != nil || string(got) != "keep me" {
				t.Fatalf("operator data changed: %q, %v", got, err)
			}
			if tc.older && configRequests.Load() != 0 {
				t.Fatal("older release fetched configuration after refusal")
			}
			if tc.older || failedUpgrade {
				for _, name := range []string{"docker-compose.yml", "config/litellm.yaml"} {
					got, err := os.ReadFile(filepath.Join(home, name))
					if err != nil || string(got) != "keep previous config" {
						t.Fatalf("%s changed although nothing was installed: %q, %v", name, got, err)
					}
				}
			}
		})
	}
}

func copyUpdateTestExecutable(t *testing.T, dst string) {
	t.Helper()
	src, err := os.Open(os.Args[0])
	if err != nil {
		t.Fatal(err)
	}
	defer src.Close()
	out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o755)
	if err != nil {
		t.Fatal(err)
	}
	_, copyErr := io.Copy(out, src)
	closeErr := out.Close()
	if copyErr != nil || closeErr != nil {
		t.Fatalf("copy isolated launcher: %v, %v", copyErr, closeErr)
	}
}
