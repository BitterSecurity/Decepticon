package infracontrol

import (
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
)

func TestNoopManager_Contract(t *testing.T) {
	var m ServiceManager = noopManager{}

	if m.Name() != "none" {
		t.Errorf("Name = %q; want \"none\"", m.Name())
	}
	if m.Available() {
		t.Error("Available() = true; noop must always be unavailable")
	}
	if ok, err := m.Installed(); ok || err != nil {
		t.Errorf("Installed() = (%v,%v); want (false,nil)", ok, err)
	}
	if ok, err := m.Active(); ok || err != nil {
		t.Errorf("Active() = (%v,%v); want (false,nil)", ok, err)
	}
	if err := m.Install(InstallSpec{}); err == nil {
		t.Error("Install on noop must error so callers know the host can't host a managed daemon")
	}
	if err := m.Uninstall(); err != nil {
		t.Errorf("Uninstall on noop must be a clean no-op, got %v", err)
	}
	if err := m.Start(); err == nil {
		t.Error("Start on noop must return ErrNotInstalled equivalent so launcher falls back to spawn")
	}
	if err := m.Stop(); err != nil {
		t.Errorf("Stop on noop must be a clean no-op, got %v", err)
	}
}

func TestDetectServiceManager_ReturnsCorrectShape(t *testing.T) {
	m := DetectServiceManager()
	if m == nil {
		t.Fatal("DetectServiceManager returned nil")
	}
	// Two valid outcomes:
	//   - the platform's manager is wired up and Available() probes
	//     decide whether it's actually usable on this host
	//   - the noop manager is returned for unsupported platforms
	switch runtime.GOOS {
	case "linux":
		if _, ok := m.(*SystemdManager); !ok {
			if _, noop := m.(noopManager); !noop {
				t.Errorf("Linux returned %T; want *SystemdManager or noopManager", m)
			}
		}
	case "darwin":
		if _, ok := m.(*LaunchdManager); !ok {
			if _, noop := m.(noopManager); !noop {
				t.Errorf("Darwin returned %T; want *LaunchdManager or noopManager", m)
			}
		}
	default:
		if _, ok := m.(noopManager); !ok {
			t.Errorf("GOOS=%s returned %T; want noopManager", runtime.GOOS, m)
		}
	}
}

func TestComposeProjectName_EnvOverrideWins(t *testing.T) {
	t.Setenv("DECEPTICON_STACK_NAME", "stack2")
	t.Setenv(ComposeProjectEnv, "decepticon-vendor-dev")
	if got := ComposeProjectName(); got != "decepticon-vendor-dev" {
		t.Errorf("ComposeProjectName = %q; want explicit override %q", got, "decepticon-vendor-dev")
	}
}

func TestComposeProjectName_FallsBackToStackName(t *testing.T) {
	t.Setenv(ComposeProjectEnv, "")
	t.Setenv("DECEPTICON_STACK_NAME", "stack2")
	if got := ComposeProjectName(); got != "decepticon-stack2" {
		t.Errorf("ComposeProjectName = %q; want fallback %q", got, "decepticon-stack2")
	}
	t.Setenv("DECEPTICON_STACK_NAME", "")
	if got := ComposeProjectName(); got != "decepticon" {
		t.Errorf("ComposeProjectName = %q; want fallback %q", got, "decepticon")
	}
}

func TestComposeCommandEnv_NormalizesUnsetVars(t *testing.T) {
	os.Unsetenv("DECEPTICON_STACK_NAME")
	os.Unsetenv(ComposeProjectEnv)
	env, err := ComposeCommandEnv()
	if err != nil {
		t.Fatal(err)
	}
	var sawStack, sawProject bool
	for _, e := range env {
		if e == "DECEPTICON_STACK_NAME=" {
			sawStack = true
		}
		if e == ComposeProjectEnv+"=" {
			sawProject = true
		}
	}
	if !sawStack {
		t.Error("ComposeCommandEnv must inject empty DECEPTICON_STACK_NAME so compose's --env-file does not silently disagree with the launcher")
	}
	if !sawProject {
		t.Error("ComposeCommandEnv must inject empty DECEPTICON_COMPOSE_PROJECT for the same reason")
	}
}

func TestComposeCommandEnvRefreshesLiteLLMUserFromCurrentConfig(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_LITELLM_USER", "")
	path := filepath.Join(home, ".env")
	if err := os.WriteFile(path, []byte("DECEPTICON_LITELLM_USER=1234:2345\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		config, want string
		wantErr      bool
	}{
		{config: "1234:2345", want: "DECEPTICON_LITELLM_USER=1234:2345"},
		{config: "3456:4567", want: "DECEPTICON_LITELLM_USER=3456:4567"},
		{config: "0:0", wantErr: true},
	} {
		if err := os.WriteFile(path, []byte("DECEPTICON_LITELLM_USER="+tc.config+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}
		env, err := ComposeCommandEnv()
		if (err != nil) != tc.wantErr {
			t.Fatalf("config %q: error %v, want error %v", tc.config, err, tc.wantErr)
		}
		if !tc.wantErr && !slices.Contains(env, tc.want) {
			t.Fatalf("config %q: missing %q", tc.config, tc.want)
		}
	}
}

func TestComposeCommandEnvWithoutConfigUsesNonRootDefault(t *testing.T) {
	t.Setenv("DECEPTICON_HOME", t.TempDir())
	t.Setenv("DECEPTICON_LITELLM_USER", "")
	t.Setenv("DECEPTICON_RUNTIME_USER", "")
	env, err := ComposeCommandEnv()
	if err != nil {
		t.Fatal(err)
	}
	want, err := LiteLLMRuntimeUserFor(runtime.GOOS, os.Getuid(), os.Getgid(), "")
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Contains(env, "DECEPTICON_LITELLM_USER="+want) {
		t.Fatalf("missing non-root default user %q", want)
	}
	runtimeUser, err := AgentRuntimeUserFor(runtime.GOOS, os.Getuid(), os.Getgid(), "")
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Contains(env, "DECEPTICON_RUNTIME_USER="+runtimeUser) {
		t.Fatalf("missing agent runtime user %q", runtimeUser)
	}
}

func TestAgentRuntimeUserForRequiresNonRootAndDefaultsToHostOwner(t *testing.T) {
	if got, err := AgentRuntimeUserFor("linux", 1234, 2345, ""); err != nil || got != "1234:2345" {
		t.Fatalf("Linux owner = %q, %v", got, err)
	}
	if got, err := AgentRuntimeUserFor("darwin", 1234, 2345, ""); err != nil || got != "10001:10001" {
		t.Fatalf("Docker Desktop fallback = %q, %v", got, err)
	}
	if _, err := AgentRuntimeUserFor("linux", 1234, 2345, "0:0"); err == nil {
		t.Fatal("root runtime user accepted")
	}
	if _, err := AgentRuntimeUserFor("linux", 1234, 2345, "10001:10001"); err == nil {
		t.Fatal("runtime user differing from trusted state owner accepted")
	}
	if _, err := AgentRuntimeUserFor("linux", 0, 0, ""); err == nil {
		t.Fatal("root launcher silently selected an unreadable private scope owner")
	}
	if _, err := AgentRuntimeUserFor("linux", 1234, 0, ""); err == nil {
		t.Fatal("root primary group silently selected an unreadable private scope owner")
	}
}

func TestStackName_SanitizesEnv(t *testing.T) {
	cases := []struct{ in, want string }{
		{"", ""},
		{"stack2", "stack2"},
		{"STACK2", "-----2"},         // uppercase replaced; digits preserved
		{"with space", "with-space"}, // space normalized
		{"a$b", "a-b"},               // special normalized
		{strings.Repeat("x", 64), strings.Repeat("x", 32)}, // truncated
	}
	for _, c := range cases {
		t.Setenv("DECEPTICON_STACK_NAME", c.in)
		got := StackName()
		if got != c.want {
			t.Errorf("StackName(%q) = %q; want %q", c.in, got, c.want)
		}
	}
}
