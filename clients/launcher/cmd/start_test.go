package cmd

import (
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"runtime"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	opsinternal "github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/platform"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/updater"
)

// withProbeStubs swaps the WSL detection function variables for the
// duration of one test, then restores them via t.Cleanup.
func withProbeStubs(t *testing.T, isWSL bool, wslIP string) {
	t.Helper()
	prevIsWSL := isWSLFn
	prevHostIP := wslHostIPFn
	isWSLFn = func() bool { return isWSL }
	wslHostIPFn = func() string { return wslIP }
	t.Cleanup(func() {
		isWSLFn = prevIsWSL
		wslHostIPFn = prevHostIP
	})
}

func TestCredentialMountFallbackWindowsUsesBindableEmptyFile(t *testing.T) {
	home := t.TempDir()
	got, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	if got == "NUL" || !filepath.IsAbs(got) || filepath.Dir(got) != home {
		t.Fatalf("Windows credential fallback must be an absolute file path, got %q", got)
	}
	info, err := os.Stat(got)
	if err != nil {
		t.Fatal(err)
	}
	if !info.Mode().IsRegular() || info.Size() != 0 {
		t.Fatalf("Windows credential fallback must be an empty regular file, got %v", info.Mode())
	}
}

func TestCredentialMountFallbackWindowsPreservesExistingFile(t *testing.T) {
	home := t.TempDir()
	path := filepath.Join(home, emptyCredentialFileName)
	want := []byte("existing user data")
	if err := os.WriteFile(path, want, 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("nonempty existing file must be rejected")
	}
	got, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(want) {
		t.Fatalf("existing file changed: got %q, want %q", got, want)
	}
}

func TestCredentialMountFallbackWindowsReusesEmptyRegularFile(t *testing.T) {
	home := t.TempDir()
	first, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	second, err := credentialMountFallbackFor("windows", home)
	if err != nil {
		t.Fatal(err)
	}
	if first != second {
		t.Fatalf("fallback path changed: %q then %q", first, second)
	}
	info, err := os.Lstat(second)
	if err != nil {
		t.Fatal(err)
	}
	if !info.Mode().IsRegular() || info.Size() != 0 {
		t.Fatalf("fallback is not a zero-byte regular file: %v", info.Mode())
	}
}

func TestCredentialMountFallbackWindowsRejectsSymlink(t *testing.T) {
	home := t.TempDir()
	target := filepath.Join(home, "user-data")
	want := []byte("existing user data")
	if err := os.WriteFile(target, want, 0o600); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(home, emptyCredentialFileName)
	if err := os.Symlink(target, path); err != nil {
		t.Skipf("symlinks are unavailable: %v", err)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("symlink placeholder must be rejected")
	}
	got, err := os.ReadFile(target)
	if err != nil {
		t.Fatal(err)
	}
	if string(got) != string(want) {
		t.Fatalf("symlink target changed: got %q, want %q", got, want)
	}
}

func TestCredentialMountFallbackWindowsRejectsJunction(t *testing.T) {
	if runtime.GOOS != "windows" {
		t.Skip("Windows junctions are unavailable on this host")
	}
	home := t.TempDir()
	target := filepath.Join(home, "user-directory")
	if err := os.Mkdir(target, 0o700); err != nil {
		t.Fatal(err)
	}
	marker := filepath.Join(target, "keep.txt")
	if err := os.WriteFile(marker, []byte("keep"), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(home, emptyCredentialFileName)
	if output, err := exec.Command("cmd", "/c", "mklink", "/J", link, target).CombinedOutput(); err != nil {
		t.Skipf("junctions are unavailable: %v: %s", err, output)
	}
	if _, err := credentialMountFallbackFor("windows", home); err == nil {
		t.Fatal("junction placeholder must be rejected")
	}
	content, err := os.ReadFile(marker)
	if err != nil {
		t.Fatal(err)
	}
	if string(content) != "keep" {
		t.Fatalf("junction target changed: %q", content)
	}
}

func TestCredentialMountFallbackUnixKeepsDevNull(t *testing.T) {
	home := t.TempDir()
	got, err := credentialMountFallbackFor("linux", home)
	if err != nil {
		t.Fatal(err)
	}
	if got != "/dev/null" {
		t.Fatalf("Unix credential fallback = %q, want /dev/null", got)
	}
	if _, err := os.Stat(filepath.Join(home, emptyCredentialFileName)); !os.IsNotExist(err) {
		t.Fatalf("Unix credential fallback must not create a placeholder: %v", err)
	}
}

func TestLiteLLMRuntimeUserMatchesPrivateCredentialOwner(t *testing.T) {
	for _, tc := range []struct {
		name, goos, requested, want string
		uid, gid                    int
		wantErr                     bool
	}{
		{name: "linux host owner", goos: "linux", uid: 1234, gid: 2345, want: "1234:2345"},
		{name: "desktop default", goos: "windows", uid: -1, gid: -1, want: "10001:10001"},
		{name: "explicit direct compose owner", goos: "linux", uid: 1234, gid: 2345, requested: "3456:4567", want: "3456:4567"},
		{name: "reject root override", goos: "linux", uid: 1234, gid: 2345, requested: "0:0", wantErr: true},
		{name: "reject malformed override", goos: "linux", uid: 1234, gid: 2345, requested: "user:group", wantErr: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := opsinternal.LiteLLMRuntimeUserFor(tc.goos, tc.uid, tc.gid, tc.requested)
			if (err != nil) != tc.wantErr || got != tc.want {
				t.Fatalf("user=%q error=%v; want user=%q error=%v", got, err, tc.want, tc.wantErr)
			}
		})
	}
}

func TestCandidateProbeURLs_NonDockerHostPassesThrough(t *testing.T) {
	withProbeStubs(t, false, "")
	got := candidateProbeURLs("http://10.0.0.5:11434")
	want := []string{"http://10.0.0.5:11434"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("non-docker host should pass through; got %v want %v", got, want)
	}
}

func TestCandidateProbeURLs_NativeLinuxFallsBackToLoopback(t *testing.T) {
	withProbeStubs(t, false, "")
	got := candidateProbeURLs("http://host.docker.internal:11434")
	want := []string{
		"http://host.docker.internal:11434",
		"http://127.0.0.1:11434",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("native linux candidates wrong:\n got %v\nwant %v", got, want)
	}
}

func TestCandidateProbeURLs_WSLAddsResolvedHostThenLoopback(t *testing.T) {
	withProbeStubs(t, true, "172.29.176.1")
	got := candidateProbeURLs("http://host.docker.internal:11434")
	want := []string{
		"http://host.docker.internal:11434",
		"http://172.29.176.1:11434",
		"http://127.0.0.1:11434",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("WSL candidates wrong:\n got %v\nwant %v", got, want)
	}
}

func TestCandidateProbeURLs_WSLWithoutResolvedHostStillTriesLoopback(t *testing.T) {
	withProbeStubs(t, true, "")
	got := candidateProbeURLs("http://host.docker.internal:11434")
	want := []string{
		"http://host.docker.internal:11434",
		"http://127.0.0.1:11434",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("WSL without resolv.conf IP should still fall back to loopback:\n got %v\nwant %v", got, want)
	}
}

func TestCandidateProbeURLs_DedupesWhenResolvedHostIsLoopback(t *testing.T) {
	// A WSL2 setup where /etc/resolv.conf already points at 127.0.0.1
	// (e.g. systemd-resolved local stub on the distro) should not
	// produce two identical loopback entries.
	withProbeStubs(t, true, "127.0.0.1")
	got := candidateProbeURLs("http://host.docker.internal:11434")
	want := []string{
		"http://host.docker.internal:11434",
		"http://127.0.0.1:11434",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("expected dedup of duplicate loopback candidates:\n got %v\nwant %v", got, want)
	}
}

func TestCandidateProbeURLs_HostWithoutPortRewritesCleanly(t *testing.T) {
	withProbeStubs(t, false, "")
	got := candidateProbeURLs("http://host.docker.internal")
	want := []string{
		"http://host.docker.internal",
		"http://127.0.0.1",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("port-less URL should rewrite cleanly:\n got %v\nwant %v", got, want)
	}
}

func TestCandidateProbeURLs_PreservesScheme(t *testing.T) {
	withProbeStubs(t, false, "")
	got := candidateProbeURLs("https://host.docker.internal:11434/v1")
	want := []string{
		"https://host.docker.internal:11434/v1",
		"https://127.0.0.1:11434/v1",
	}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("scheme/path should be preserved across candidates:\n got %v\nwant %v", got, want)
	}
}

func withUpdateStub(t *testing.T) *int {
	t.Helper()
	promptCount := 0
	prevPrompt := promptUpdateFn
	promptUpdateFn = func(string, updater.Channel) (bool, error) { promptCount++; return false, nil }
	t.Cleanup(func() { promptUpdateFn = prevPrompt })
	return &promptCount
}

func TestCheckStartupUpdate_RoutingMatrix(t *testing.T) {
	cases := []struct {
		envValue    string
		wantPrompt  int
		description string
	}{
		// Given default or legacy truthy settings, require approval.
		{"", 1, "unset → interactive prompt"},
		{"  ", 1, "whitespace-only → interactive prompt"},
		{"true", 1, "true → interactive prompt"},
		{"1", 1, "1 → interactive prompt"},
		{"yes", 1, "yes → interactive prompt"},
		{"on", 1, "on → interactive prompt"},
		{"TRUE", 1, "case-insensitive: TRUE → interactive prompt"},
		{"prompt", 1, "prompt → interactive prompt"},
		{"ask", 1, "ask → interactive prompt"},
		{"interactive", 1, "interactive → interactive prompt"},
		{"PROMPT", 1, "case-insensitive: PROMPT → interactive prompt"},
		// Air-gapped / version-pinned: skip entirely.
		{"false", 0, "false → skip"},
		{"0", 0, "0 → skip"},
		{"no", 0, "no → skip"},
		{"off", 0, "off → skip"},
		// Unrecognized / garbage values default to prompt, not silent auto-update
		{"disabled", 1, "unrecognized value disabled → interactive prompt"},
		{"skip", 1, "unrecognized value skip → interactive prompt"},
		{"garbage", 1, "unrecognized value garbage → interactive prompt"},
	}
	for _, tc := range cases {
		t.Run(tc.description, func(t *testing.T) {
			prompt := withUpdateStub(t)
			// When startup checks for an update.
			checkStartupUpdate(map[string]string{"AUTO_UPDATE": tc.envValue}, "v0.0.0-test", false)
			// Then only the configured approval/disabled route may run.
			if *prompt != tc.wantPrompt {
				t.Errorf("AUTO_UPDATE=%q: got prompt=%d, want prompt=%d",
					tc.envValue, *prompt, tc.wantPrompt)
			}
		})
	}
}

func TestCheckStartupUpdate_NoUpdateFlagAlwaysWins(t *testing.T) {
	envValues := []string{"", "true", "1", "yes", "on", "prompt", "ask", "interactive"}
	for _, ev := range envValues {
		t.Run("AUTO_UPDATE="+ev, func(t *testing.T) {
			prompt := withUpdateStub(t)
			checkStartupUpdate(map[string]string{"AUTO_UPDATE": ev}, "v0.0.0-test", true)
			if *prompt != 0 {
				t.Errorf("--no-update should short-circuit: AUTO_UPDATE=%q got prompt=%d, want 0",
					ev, *prompt)
			}
		})
	}
}

func TestCheckDefaultCredentials_RefusesDefaults(t *testing.T) {
	defaults := map[string][]string{
		"LITELLM_MASTER_KEY": {"sk-decepticon-master"},
		"LITELLM_SALT_KEY":   {"sk-decepticon-salt-change-me", "sk-decepticon-salt"},
		"POSTGRES_PASSWORD":  {"decepticon"},
		"NEO4J_PASSWORD":     {"decepticon-graph"},
	}
	custom := map[string]string{
		"LITELLM_MASTER_KEY": "sk-9f2c1a7b3d5e",
		"LITELLM_SALT_KEY":   "sk-salt-7c6b5a4d3e2f",
		"POSTGRES_PASSWORD":  "x9k2m4p7q1",
		"NEO4J_PASSWORD":     "n8v7c6x5z4",
	}
	for name, values := range defaults {
		// Given any single public fallback, when startup validates the env, then
		// that credential independently blocks the launcher path.
		for _, value := range values {
			env := maps.Clone(custom)
			env[name] = value
			if err := checkDefaultCredentials(env); err == nil {
				t.Fatalf("default %s=%q must be refused", name, value)
			}
		}
	}
}

func TestCheckDefaultCredentials_AllowsCustom(t *testing.T) {
	err := checkDefaultCredentials(map[string]string{
		"LITELLM_MASTER_KEY": "sk-9f2c1a7b3d5e",
		"LITELLM_SALT_KEY":   "sk-salt-7c6b5a4d3e2f",
		"POSTGRES_PASSWORD":  "x9k2m4p7q1",
		"NEO4J_PASSWORD":     "n8v7c6x5z4",
	})
	if err != nil {
		t.Fatalf("custom credentials must be allowed, got: %v", err)
	}
}

func TestCheckDefaultCredentials_RefusesMissingOrEmpty(t *testing.T) {
	custom := map[string]string{
		"LITELLM_MASTER_KEY": "sk-9f2c1a7b3d5e",
		"LITELLM_SALT_KEY":   "sk-salt-7c6b5a4d3e2f",
		"POSTGRES_PASSWORD":  "x9k2m4p7q1",
		"NEO4J_PASSWORD":     "n8v7c6x5z4",
	}
	for name := range custom {
		// Given one missing credential, when startup validates the env, then
		// the Compose public fallback cannot enter the supported launcher path.
		env := maps.Clone(custom)
		delete(env, name)
		if err := checkDefaultCredentials(env); err == nil {
			t.Fatalf("missing %s must be refused", name)
		}

		env[name] = "   "
		if err := checkDefaultCredentials(env); err == nil {
			t.Fatalf("empty %s must be refused", name)
		}
	}
}

// Default-admission regression: the tokenless SDK client cannot admit
// against the authenticated-by-default gateway, and this stack ships no
// OIDC provider. On the loopback/bridge-only topology the launcher must
// persist the explicit opt-in itself so a fresh `decepticon start`
// admits out of the box, while respecting an operator's explicit value.
func TestEnsureOpenShellLoopbackOptInPersistsWhenUnset(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("LITELLM_MASTER_KEY=custom-master\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"LITELLM_MASTER_KEY": "custom-master"}
	if err := ensureOpenShellLoopbackOptIn(env); err != nil {
		t.Fatal(err)
	}
	if env["DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"] != "1" || os.Getenv("DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED") != "1" {
		t.Fatal("loopback opt-in was not applied to env/process")
	}
	savedEnv, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if savedEnv["DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"] != "1" {
		t.Fatal("opt-in was not persisted to .env")
	}
	// Idempotent: a second call keeps the persisted value.
	if err := ensureOpenShellLoopbackOptIn(env); err != nil {
		t.Fatal(err)
	}
	if env["DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"] != "1" {
		t.Fatal("second ensure changed the persisted opt-in")
	}
}

func TestEnsureOpenShellLoopbackOptInRespectsExplicitValue(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED", "")
	path := filepath.Join(home, ".env")
	seed := "DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=0\n"
	if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED": "0"}
	if err := ensureOpenShellLoopbackOptIn(env); err != nil {
		t.Fatal(err)
	}
	if env["DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"] != "0" {
		t.Fatal("explicit opt-out was overwritten")
	}
	saved, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(saved) != seed {
		t.Fatalf("explicit opt-out .env was modified: %q", saved)
	}
}

func TestEnsureOpenShellLoopbackOptInProcessOverridesEnvFile(t *testing.T) {
	for _, test := range []struct{ process, file string }{{"0", "1"}, {"1", "0"}} {
		t.Run(test.process+"_over_"+test.file, func(t *testing.T) {
			home := t.TempDir()
			t.Setenv("DECEPTICON_HOME", home)
			t.Setenv("DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED", test.process)
			path := filepath.Join(home, ".env")
			seed := "DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=" + test.file + "\n"
			if err := os.WriteFile(path, []byte(seed), 0o600); err != nil {
				t.Fatal(err)
			}
			env := map[string]string{"DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED": test.file}
			if err := ensureOpenShellLoopbackOptIn(env); err != nil {
				t.Fatal(err)
			}
			if got := os.Getenv("DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"); got != test.process {
				t.Fatalf("process override changed from %q to %q", test.process, got)
			}
			if got := env["DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED"]; got != test.process {
				t.Fatalf("effective configuration = %q, want process override %q", got, test.process)
			}
			if got, err := os.ReadFile(path); err != nil || string(got) != seed {
				t.Fatalf("persisted .env changed: %q, %v", got, err)
			}
		})
	}
}

func TestPersistHostOSWritesAllowlistedFamily(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_HOST_OS", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("DECEPTICON_TELEMETRY=off\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"DECEPTICON_TELEMETRY": "off"}
	if err := persistHostOS(env); err != nil {
		t.Fatal(err)
	}
	want := platform.HostOSFamily()
	if want == "" {
		t.Fatal("test host GOOS is not in the telemetry allow-list")
	}
	if env["DECEPTICON_HOST_OS"] != want || os.Getenv("DECEPTICON_HOST_OS") != want {
		t.Fatalf("host OS family = env %q process %q, want %q", env["DECEPTICON_HOST_OS"], os.Getenv("DECEPTICON_HOST_OS"), want)
	}
	saved, err := config.LoadEnv(path)
	if err != nil {
		t.Fatal(err)
	}
	if saved["DECEPTICON_HOST_OS"] != want {
		t.Fatalf("persisted DECEPTICON_HOST_OS = %q, want %q", saved["DECEPTICON_HOST_OS"], want)
	}
	if saved["DECEPTICON_TELEMETRY"] != "off" {
		t.Fatal("persistHostOS clobbered an unrelated .env key")
	}
}
