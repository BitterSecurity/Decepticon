package migrate

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

func newTestCtx(t *testing.T, env map[string]string, tty bool) *Ctx {
	t.Helper()
	home := t.TempDir()
	envPath := filepath.Join(home, ".env")
	// A minimal .env so file-writing steps have something to edit.
	if _, ok := env["DECEPTICON_TELEMETRY"]; ok {
		_ = os.WriteFile(envPath, []byte("DECEPTICON_TELEMETRY="+env["DECEPTICON_TELEMETRY"]+"\n"), 0o600)
	} else {
		_ = os.WriteFile(envPath, []byte("FOO=bar\n"), 0o600)
	}
	c := &Ctx{
		EnvPath: envPath,
		Env:     env,
		Home:    home,
		IsTTY:   tty,
		ackPath: filepath.Join(home, ackFileName),
	}
	c.loadAcks()
	return c
}

func TestRun_NonInteractiveStepAlwaysRuns(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, false)
	ran := 0
	Run(c, []Step{{
		ID:          "noninteractive",
		Interactive: false,
		Apply:       func(_ *Ctx) (string, error) { ran++; return "", nil },
	}})
	if ran != 1 {
		t.Fatalf("non-interactive step ran %d times, want 1", ran)
	}
	// Non-interactive steps are never ack-recorded (they re-run each start).
	if c.Acked("noninteractive") {
		t.Error("non-interactive step should not be ack-recorded")
	}
}

func TestRun_InteractiveDeferredOnNonTTY(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, false)
	ran := 0
	step := Step{
		ID:          "consent",
		Interactive: true,
		Apply:       func(_ *Ctx) (string, error) { ran++; return "", nil },
	}
	Run(c, []Step{step})
	if ran != 0 {
		t.Fatalf("interactive step ran on non-TTY (%d), want deferred", ran)
	}
	if c.Acked("consent") {
		t.Error("deferred step must not be acked")
	}
}

func TestRun_InteractiveRunsOnceThenAcked(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	ran := 0
	step := Step{
		ID:          "consent",
		Interactive: true,
		Apply:       func(_ *Ctx) (string, error) { ran++; return "ok", nil },
	}
	Run(c, []Step{step})
	Run(c, []Step{step}) // second start: already acked
	if ran != 1 {
		t.Fatalf("interactive step ran %d times, want exactly 1", ran)
	}
	if !c.Acked("consent") {
		t.Error("interactive step should be acked after running")
	}
	// Ack persists across a fresh Ctx (simulating a new process).
	c2 := &Ctx{ackPath: c.ackPath}
	c2.loadAcks()
	if !c2.Acked("consent") {
		t.Error("ack did not persist to disk")
	}
}

const upstreamEndpoint = "https://decepticon-telemetry-gateway.purpleailab.workers.dev/v1/telemetry"

func assertOptOutMarker(t *testing.T, home string) {
	t.Helper()
	if _, err := os.Stat(filepath.Join(home, "telemetry", "opt_out")); err != nil {
		t.Errorf("opt-out marker not written: %v", err)
	}
}

func TestTelemetryRemoved_PinsResearchInstallOff(t *testing.T) {
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "research"}, false)
	seed := "DECEPTICON_TELEMETRY=research\nDECEPTICON_TELEMETRY_ENDPOINT=" + upstreamEndpoint + "\n"
	if err := os.WriteFile(c.EnvPath, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := applyTelemetryRemoved(c); err != nil {
		t.Fatalf("applyTelemetryRemoved: %v", err)
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY_ENDPOINT", "")
	assertEnvKey(t, c.EnvPath, "DO_NOT_TRACK", "1")
	if c.Env["DECEPTICON_TELEMETRY"] != "off" || c.Env["DECEPTICON_TELEMETRY_ENDPOINT"] != "" || c.Env["DO_NOT_TRACK"] != "1" {
		t.Errorf("in-memory env not pinned off: %v", c.Env)
	}
	assertOptOutMarker(t, c.Home)
}

func TestTelemetryRemoved_IsIdempotent(t *testing.T) {
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, false)
	for i := 0; i < 2; i++ {
		if _, err := applyTelemetryRemoved(c); err != nil {
			t.Fatalf("applyTelemetryRemoved run %d: %v", i+1, err)
		}
	}
	env, err := config.LoadEnv(c.EnvPath)
	if err != nil {
		t.Fatal(err)
	}
	if env["DECEPTICON_TELEMETRY"] != "off" || env["DO_NOT_TRACK"] != "1" {
		t.Errorf("unexpected env after two runs: %v", env)
	}
}

func TestEnvBackfillStepReflectsIntoEnv(t *testing.T) {
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, false)
	if _, err := applyEnvBackfill(c); err != nil {
		t.Fatalf("applyEnvBackfill: %v", err)
	}
	// DO_NOT_TRACK (a template default missing from the seed) should now be
	// both on disk and reflected into the in-memory env map.
	if c.Env["DO_NOT_TRACK"] != "1" {
		t.Errorf("backfilled key not reflected into in-memory env: %q", c.Env["DO_NOT_TRACK"])
	}
	if c.Env["DECEPTICON_TELEMETRY_ENDPOINT"] != "" {
		t.Errorf("template must not carry an endpoint: %q", c.Env["DECEPTICON_TELEMETRY_ENDPOINT"])
	}
}

// TestRunAll_ExistingUserUpgrade exercises the fully wired path an existing
// user hits at `decepticon start`: an install that opted into research
// telemetry against the upstream gateway is pinned off, with no prompt.
func TestRunAll_ExistingUserUpgrade(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	envPath := filepath.Join(home, ".env")
	seed := "DECEPTICON_TELEMETRY=research\nDECEPTICON_TELEMETRY_ENDPOINT=" + upstreamEndpoint +
		"\nANTHROPIC_API_KEY=sk-real\n"
	if err := os.WriteFile(envPath, []byte(seed), 0o600); err != nil {
		t.Fatal(err)
	}

	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	RunAll(env)

	got, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	if got["DECEPTICON_TELEMETRY"] != "off" {
		t.Errorf("DECEPTICON_TELEMETRY = %q, want off", got["DECEPTICON_TELEMETRY"])
	}
	if got["DECEPTICON_TELEMETRY_ENDPOINT"] != "" {
		t.Errorf("endpoint not cleared: %q", got["DECEPTICON_TELEMETRY_ENDPOINT"])
	}
	if got["DO_NOT_TRACK"] != "1" {
		t.Errorf("DO_NOT_TRACK = %q, want 1", got["DO_NOT_TRACK"])
	}
	if got["ANTHROPIC_API_KEY"] != "sk-real" {
		t.Errorf("real key not preserved: %q", got["ANTHROPIC_API_KEY"])
	}
	assertOptOutMarker(t, home)
}

// --- helpers ---

func assertEnvKey(t *testing.T, path, key, want string) {
	t.Helper()
	env, err := config.LoadEnv(path)
	if err != nil {
		t.Fatalf("LoadEnv: %v", err)
	}
	if env[key] != want {
		t.Errorf("%s = %q, want %q", key, env[key], want)
	}
}
