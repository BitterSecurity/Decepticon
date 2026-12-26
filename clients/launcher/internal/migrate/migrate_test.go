package migrate

import (
	"os"
	"path/filepath"
	"strings"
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

func TestTelemetryReconsent_Yes(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	defer swapConfirm(true)()
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, true)
	if _, err := applyTelemetryReconsent(c); err != nil {
		t.Fatalf("applyTelemetryReconsent: %v", err)
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "basic")
	if c.Env["DECEPTICON_TELEMETRY"] != "basic" {
		t.Errorf("in-memory env not updated: %q", c.Env["DECEPTICON_TELEMETRY"])
	}
}

func TestTelemetryReconsent_No(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	defer swapConfirm(false)()
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, true)
	if _, err := applyTelemetryReconsent(c); err != nil {
		t.Fatalf("applyTelemetryReconsent: %v", err)
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")
}

func TestTelemetryReconsent_HardOptOutDoNotTrack(t *testing.T) {
	// DO_NOT_TRACK must skip the prompt entirely and leave the value alone.
	called := false
	restore := confirm
	confirm = func(_, _, _, _ string, _ bool) bool { called = true; return true }
	defer func() { confirm = restore }()

	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off", "DO_NOT_TRACK": "1"}, true)
	if _, err := applyTelemetryReconsent(c); err != nil {
		t.Fatalf("applyTelemetryReconsent: %v", err)
	}
	if called {
		t.Error("prompt shown despite DO_NOT_TRACK")
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")
}

func TestTelemetryReconsent_HardOptOutMarker(t *testing.T) {
	called := false
	restore := confirm
	confirm = func(_, _, _, _ string, _ bool) bool { called = true; return true }
	defer func() { confirm = restore }()

	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, true)
	markerDir := filepath.Join(c.Home, "telemetry")
	if err := os.MkdirAll(markerDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(markerDir, "opt_out"), []byte("opted out\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := applyTelemetryReconsent(c); err != nil {
		t.Fatalf("applyTelemetryReconsent: %v", err)
	}
	if called {
		t.Error("prompt shown despite opt-out marker")
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")
}

func TestEnvBackfillStepReflectsIntoEnv(t *testing.T) {
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, false)
	if _, err := applyEnvBackfill(c); err != nil {
		t.Fatalf("applyEnvBackfill: %v", err)
	}
	// The endpoint (a template default missing from the seed) should now be
	// both on disk and reflected into the in-memory env map.
	if c.Env["DECEPTICON_TELEMETRY_ENDPOINT"] == "" {
		t.Error("backfilled key not reflected into in-memory env")
	}
}

var basicDisclosure = []string{
	"Basic telemetry includes the objectives and messages you write.",
	"Masking is best-effort: recognized identifiers become placeholders, " +
		"a step that still looks like an identifier is dropped, and other " +
		"names or details in free text can remain.",
}

func normalizeSpace(s string) string { return strings.Join(strings.Fields(s), " ") }

func TestTelemetryReconsent_DisclosesBasicContent(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	var shown string
	restore := confirm
	confirm = func(title, desc, _, _ string, _ bool) bool { shown = title + "\n" + desc; return false }
	defer func() { confirm = restore }()

	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "off"}, true)
	if _, err := applyTelemetryReconsent(c); err != nil {
		t.Fatalf("applyTelemetryReconsent: %v", err)
	}
	doc, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "TELEMETRY.md"))
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range basicDisclosure {
		if !strings.Contains(normalizeSpace(shown), want) {
			t.Errorf("consent prompt missing %q:\n%s", want, shown)
		}
		if !strings.Contains(normalizeSpace(string(doc)), want) {
			t.Errorf("TELEMETRY.md missing %q", want)
		}
	}
	if strings.Contains(strings.ToLower(shown), "raw prompts") {
		t.Errorf("consent prompt still claims raw prompts are never sent:\n%s", shown)
	}
}

func TestRunAll_ExistingUserUpgrade(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	envPath := filepath.Join(home, ".env")
	// A pre-#706 .env: telemetry off, NO endpoint key at all.
	if err := os.WriteFile(envPath, []byte("DECEPTICON_TELEMETRY=off\nANTHROPIC_API_KEY=sk-real\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	defer swapConfirm(true)()
	restoreTTY := isInteractive
	isInteractive = func() bool { return true }
	defer func() { isInteractive = restoreTTY }()

	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	RunAll(env)

	got, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	if got["DECEPTICON_TELEMETRY_ENDPOINT"] == "" {
		t.Error("endpoint not backfilled for existing user")
	}
	if got["DECEPTICON_TELEMETRY"] != "basic" {
		t.Errorf("DECEPTICON_TELEMETRY = %q, want basic after consent", got["DECEPTICON_TELEMETRY"])
	}
	if got["ANTHROPIC_API_KEY"] != "sk-real" {
		t.Errorf("real key not preserved: %q", got["ANTHROPIC_API_KEY"])
	}

	// Second start: consent must NOT be asked again.
	asked := false
	confirm = func(_, _, _, _ string, _ bool) bool { asked = true; return true }
	env2, _ := config.LoadEnv(envPath)
	RunAll(env2)
	if asked {
		t.Error("re-consent prompt fired a second time (ack not honored)")
	}
}

func TestTelemetryPolicyChange_HoldsBasicWithoutTTY(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": "basic"}, false)
	if _, err := holdTelemetryUntilReconsent(c); err != nil {
		t.Fatal(err)
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")

	// A hand-edit after the hold is the user's own choice.
	c.Env["DECEPTICON_TELEMETRY"] = "basic"
	if note, err := holdTelemetryUntilReconsent(c); err != nil || note != "" {
		t.Fatalf("second hold acted: note=%q err=%v", note, err)
	}
}

func TestTelemetryPolicyChange_WhoIsAskedAgain(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	for mode, wantAsked := range map[string]bool{"basic": true, "off": false, "research": false} {
		asked := false
		restore := confirm
		confirm = func(_, _, _, _ string, _ bool) bool { asked = true; return false }
		c := newTestCtx(t, map[string]string{"DECEPTICON_TELEMETRY": mode}, true)
		if err := c.ack(previousTelemetryPolicyID); err != nil {
			t.Fatal(err)
		}
		Run(c, Registry()[len(Registry())-1:])
		confirm = restore
		if asked != wantAsked {
			t.Errorf("%s: asked = %v, want %v", mode, asked, wantAsked)
		}
	}
}

// --- helpers ---

func swapConfirm(answer bool) func() {
	restore := confirm
	confirm = func(_, _, _, _ string, _ bool) bool { return answer }
	return func() { confirm = restore }
}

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

func TestNeutralizeStockPlaceholders_ExistingEnvAfterUpdate(t *testing.T) {
	// Scenario: user installed an older release whose template shipped
	// active LM Studio / custom OpenAI placeholder lines, then updated
	// the binary. Backfill never rewrites existing values, so the
	// placeholders are still in .env; the migration must comment the
	// exact stock lines out while leaving real user values untouched.
	home := t.TempDir()
	envPath := filepath.Join(home, ".env")
	content := "ANTHROPIC_API_KEY=sk-ant-real-user-key\n" +
		"LMSTUDIO_API_BASE=http://host.docker.internal:1234/v1\n" +
		"LMSTUDIO_MODEL=your-lmstudio-model-here\n" +
		"CUSTOM_OPENAI_API_BASE=https://llm.internal.corp/v1\n" +
		"CUSTOM_OPENAI_MODEL=your-custom-openai-model-here\n"
	if err := os.WriteFile(envPath, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	c := &Ctx{EnvPath: envPath, Env: env, Home: home}
	note, err := applyNeutralizeStockLocalPlaceholders(c)
	if err != nil {
		t.Fatal(err)
	}
	if note == "" {
		t.Fatal("expected a migration note")
	}
	after, _ := os.ReadFile(envPath)
	text := string(after)
	for _, want := range []string{
		"ANTHROPIC_API_KEY=sk-ant-real-user-key",
		"CUSTOM_OPENAI_API_BASE=https://llm.internal.corp/v1", // real user value kept
		"# LMSTUDIO_MODEL=your-lmstudio-model-here",
		"# CUSTOM_OPENAI_MODEL=your-custom-openai-model-here",
	} {
		if !strings.Contains(text, want) {
			t.Errorf("missing %q in:\n%s", want, text)
		}
	}
	if _, ok := c.Env["LMSTUDIO_MODEL"]; ok {
		t.Error("LMSTUDIO_MODEL should be removed from in-memory env")
	}
	if _, err := os.Stat(envPath + ".pre-placeholder-migration.bak"); err != nil {
		t.Errorf("backup missing: %v", err)
	}
	// Idempotent: second run is a no-op.
	env2, _ := config.LoadEnv(envPath)
	c2 := &Ctx{EnvPath: envPath, Env: env2, Home: home}
	note2, err := applyNeutralizeStockLocalPlaceholders(c2)
	if err != nil || note2 != "" {
		t.Errorf("second run = (%q, %v), want no-op", note2, err)
	}
}

func TestNeutralizeStockPlaceholders_RealModelUntouched(t *testing.T) {
	home := t.TempDir()
	envPath := filepath.Join(home, ".env")
	content := "LMSTUDIO_API_BASE=http://host.docker.internal:1234/v1\nLMSTUDIO_MODEL=qwen-coder\n"
	if err := os.WriteFile(envPath, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	env, _ := config.LoadEnv(envPath)
	c := &Ctx{EnvPath: envPath, Env: env, Home: home}
	note, err := applyNeutralizeStockLocalPlaceholders(c)
	if err != nil || note != "" {
		t.Fatalf("real config must be untouched, got (%q, %v)", note, err)
	}
	after, _ := os.ReadFile(envPath)
	if string(after) != content {
		t.Errorf("file changed:\n%s", after)
	}
}
