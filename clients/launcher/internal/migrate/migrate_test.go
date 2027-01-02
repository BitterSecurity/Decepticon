package migrate

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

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

func TestOptOutMarkerContract(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "..", "..", "..", "contracts", "privacy", "opt-out-markers.json"))
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name     string `json:"name"`
		Kind     string `json:"kind"`
		OptedOut bool   `json:"opted_out"`
	}
	if err := json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, test := range cases {
		t.Run(test.Name, func(t *testing.T) {
			home := t.TempDir()
			folder := filepath.Join(home, "telemetry")
			marker := filepath.Join(folder, "opt_out")
			if test.Kind == "parent_not_directory" {
				if err := os.WriteFile(folder, []byte("private"), 0o600); err != nil {
					t.Fatal(err)
				}
			} else if test.Kind == "parent_symlink" {
				target := filepath.Join(home, "other-telemetry")
				if err := os.Mkdir(target, 0o700); err != nil {
					t.Fatal(err)
				}
				if err := os.Symlink(target, folder); err != nil {
					if runtime.GOOS == "windows" {
						t.Skipf("symlink creation unavailable: %v", err)
					}
					t.Fatal(err)
				}
			} else {
				if err := os.Mkdir(folder, 0o700); err != nil {
					t.Fatal(err)
				}
				switch test.Kind {
				case "absent":
				case "file":
					if err := os.WriteFile(marker, []byte("keep"), 0o600); err != nil {
						t.Fatal(err)
					}
				case "directory":
					if err := os.Mkdir(marker, 0o700); err != nil {
						t.Fatal(err)
					}
				case "dangling_symlink":
					if err := os.Symlink("missing", marker); err != nil {
						if runtime.GOOS == "windows" {
							t.Skipf("symlink creation unavailable: %v", err)
						}
						t.Fatal(err)
					}
				default:
					t.Fatalf("unexpected marker kind %q", test.Kind)
				}
			}
			if actual := hasOptOutMarker(home); actual != test.OptedOut {
				t.Fatalf("hasOptOutMarker = %t, want %t", actual, test.OptedOut)
			}
		})
	}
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
	"With the default endpoint, telemetry goes through BitterSecurity's Cloudflare Worker " +
		"to its PostHog project.",
	"Basic telemetry includes the objectives and messages you write.",
	"Masking is best-effort: recognized identifiers become placeholders, " +
		"a step that still looks like an identifier is dropped, and other " +
		"names or details in free text can remain.",
	"The code sets no retention period for events or training exports.",
	"Turning sharing off does not delete data already sent.",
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
	docText := normalizeSpace(string(doc))
	for _, want := range []string{
		"A start without a terminal sets `off` until you can answer.",
		"Setting `DECEPTICON_TELEMETRY=basic` again before that answer does not count as consent.",
	} {
		if !strings.Contains(docText, want) {
			t.Errorf("TELEMETRY.md missing %q", want)
		}
	}
	if strings.Contains(docText, "sets `off` once") {
		t.Error("TELEMETRY.md still says a start without a terminal sets off once")
	}
}

func TestRunAll_ExistingUserUpgrade(t *testing.T) {
	t.Setenv("DO_NOT_TRACK", "")
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", filepath.Join(home, "missing-python-store"))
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

	c.Env["DECEPTICON_TELEMETRY"] = "basic"
	if err := config.SetEnvKey(c.EnvPath, "DECEPTICON_TELEMETRY", "basic"); err != nil {
		t.Fatal(err)
	}
	if _, err := holdTelemetryUntilReconsent(c); err != nil {
		t.Fatal(err)
	}
	assertEnvKey(t, c.EnvPath, "DECEPTICON_TELEMETRY", "off")
}

func seedUpgradeHome(t *testing.T, mode string) (home, envPath string) {
	t.Helper()
	home = t.TempDir()
	envPath = filepath.Join(home, ".env")
	body := "DECEPTICON_TELEMETRY=" + mode + "\nDECEPTICON_TELEMETRY_ENDPOINT=https://example.invalid/v1/telemetry\n"
	if err := os.WriteFile(envPath, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	acks, err := json.Marshal(map[string]string{previousTelemetryPolicyID: "acked"})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, ackFileName), acks, 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DO_NOT_TRACK", "")
	t.Setenv("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", filepath.Join(home, "missing-python-store"))
	return home, envPath
}

func runAllOnce(t *testing.T, envPath string, tty bool, answer bool) (asked bool) {
	t.Helper()
	restoreTTY := isInteractive
	isInteractive = func() bool { return tty }
	defer func() { isInteractive = restoreTTY }()
	restoreConfirm := confirm
	confirm = func(_, _, _, _ string, _ bool) bool {
		asked = true
		return answer
	}
	defer func() { confirm = restoreConfirm }()
	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	RunAll(env)
	return asked
}

func telemetryOnDisk(t *testing.T, envPath string) string {
	t.Helper()
	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	return env["DECEPTICON_TELEMETRY"]
}

func ackRecorded(t *testing.T, home, id string) bool {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(home, ackFileName))
	if err != nil {
		if os.IsNotExist(err) {
			return false
		}
		t.Fatal(err)
	}
	var acks map[string]string
	if err := json.Unmarshal(data, &acks); err != nil {
		t.Fatal(err)
	}
	_, ok := acks[id]
	return ok
}

func TestRunAll_FirstTTYReasksEarlierBasic(t *testing.T) {
	home, envPath := seedUpgradeHome(t, "basic")
	if asked := runAllOnce(t, envPath, true, false); !asked {
		t.Fatal("first TTY start did not re-ask an earlier basic choice")
	}
	if got := telemetryOnDisk(t, envPath); got != "off" {
		t.Fatalf("DECEPTICON_TELEMETRY = %q, want off after No", got)
	}
	if !ackRecorded(t, home, TelemetryPolicyID) {
		t.Fatal("current policy was not acked after the TTY answer")
	}
}

func TestRunAll_NonTTYHoldThenLaterTTYReasks(t *testing.T) {
	home, envPath := seedUpgradeHome(t, "basic")
	if asked := runAllOnce(t, envPath, false, false); asked {
		t.Fatal("non-TTY start asked")
	}
	if got := telemetryOnDisk(t, envPath); got != "off" {
		t.Fatalf("after hold DECEPTICON_TELEMETRY = %q, want off", got)
	}
	if !ackRecorded(t, home, telemetryHoldID) {
		t.Fatal("hold ack was not recorded")
	}
	if ackRecorded(t, home, TelemetryPolicyID) {
		t.Fatal("non-TTY hold silently acked the current policy")
	}

	if asked := runAllOnce(t, envPath, true, false); !asked {
		t.Fatal("later TTY start after hold did not re-ask")
	}
	if got := telemetryOnDisk(t, envPath); got != "off" {
		t.Fatalf("after later TTY No DECEPTICON_TELEMETRY = %q, want off", got)
	}
	if !ackRecorded(t, home, TelemetryPolicyID) {
		t.Fatal("current policy was not acked after the later TTY answer")
	}
}

func TestRunAll_HoldThenHandEditBasicStaysOffUntilAnswer(t *testing.T) {
	home, envPath := seedUpgradeHome(t, "basic")
	if asked := runAllOnce(t, envPath, false, false); asked {
		t.Fatal("non-TTY start asked")
	}
	if err := config.SetEnvKey(envPath, "DECEPTICON_TELEMETRY", "basic"); err != nil {
		t.Fatal(err)
	}
	if asked := runAllOnce(t, envPath, false, false); asked {
		t.Fatal("non-TTY start after hand-edit asked")
	}
	if got := telemetryOnDisk(t, envPath); got != "off" {
		t.Fatalf("hand-edit back to basic left DECEPTICON_TELEMETRY = %q, want off until the user answers", got)
	}
	if ackRecorded(t, home, TelemetryPolicyID) {
		t.Fatal("hand-edit path silently acked the current policy")
	}

	if asked := runAllOnce(t, envPath, true, true); !asked {
		t.Fatal("TTY start after hold and hand-edit did not re-ask")
	}
	if got := telemetryOnDisk(t, envPath); got != "basic" {
		t.Fatalf("after Yes DECEPTICON_TELEMETRY = %q, want basic", got)
	}
}

func TestRunAll_FreshInstallStaysBasic(t *testing.T) {
	home := t.TempDir()
	envPath := filepath.Join(home, ".env")
	if err := os.WriteFile(envPath, []byte("DECEPTICON_TELEMETRY=basic\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	acks, err := json.Marshal(map[string]string{TelemetryPolicyID: "acked"})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, ackFileName), acks, 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DO_NOT_TRACK", "")
	t.Setenv("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", filepath.Join(home, "missing-python-store"))

	if asked := runAllOnce(t, envPath, true, false); asked {
		t.Fatal("fresh install TTY start re-asked")
	}
	if asked := runAllOnce(t, envPath, false, false); asked {
		t.Fatal("fresh install non-TTY start asked")
	}
	if got := telemetryOnDisk(t, envPath); got != "basic" {
		t.Fatalf("fresh install DECEPTICON_TELEMETRY = %q, want basic", got)
	}
}

func TestRunAll_ResearchAndEarlierOffAreNotReasked(t *testing.T) {
	for _, mode := range []string{"research", "off"} {
		_, envPath := seedUpgradeHome(t, mode)
		if asked := runAllOnce(t, envPath, true, false); asked {
			t.Fatalf("%s: TTY start re-asked", mode)
		}
		if got := telemetryOnDisk(t, envPath); got != mode {
			t.Fatalf("%s: stored value became %q", mode, got)
		}
	}
}

func TestRunAll_AnsweredPolicyHonorsLaterBasicEdit(t *testing.T) {
	_, envPath := seedUpgradeHome(t, "basic")
	if asked := runAllOnce(t, envPath, true, true); !asked {
		t.Fatal("first TTY start did not ask")
	}
	if err := config.SetEnvKey(envPath, "DECEPTICON_TELEMETRY", "basic"); err != nil {
		t.Fatal(err)
	}
	if asked := runAllOnce(t, envPath, false, false); asked {
		t.Fatal("non-TTY start asked after the user already answered")
	}
	if got := telemetryOnDisk(t, envPath); got != "basic" {
		t.Fatalf("after a recorded answer, hand-edit basic became %q", got)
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

func seedPythonStore(t *testing.T, home string) string {
	t.Helper()
	dir := filepath.Join(home, ".langgraph_api")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{".langgraph_ops.pckl", ".langgraph_checkpoint.1.pckl"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(name+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

func swapPythonCheckpointHooks(t *testing.T, store string, migrateErr error) (asked *bool, migrated *int) {
	t.Helper()
	bin := filepath.Join(t.TempDir(), "python_checkpoint_migrate")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv(pythonCheckpointBinEnv, bin)
	asked = new(bool)
	migrated = new(int)
	restoreFind := findPythonCheckpointStore
	restoreMigrate := migratePythonCheckpoints
	restoreAsk := askPythonCheckpointConsent
	restoreTarget := probeExistingCheckpointTarget
	restoreMarker := probeCheckpointMigrationMarker
	restoreIdentity := probeCheckpointTargetIdentity
	restorePostgresState := hasExistingPostgresState
	findPythonCheckpointStore = func(_ *Ctx) (string, error) {
		return store, nil
	}
	migratePythonCheckpoints = func(_ *Ctx, got string) error {
		*migrated++
		if got != store {
			t.Errorf("migrate store = %q, want %q", got, store)
		}
		return migrateErr
	}
	askPythonCheckpointConsent = func() (bool, error) {
		*asked = true
		return false, nil
	}
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return false, nil }
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return false, nil }
	probeCheckpointTargetIdentity = func(*Ctx) (string, string, string, error) { return "fixture-cluster", "absent", "fixture-storage", nil }
	hasExistingPostgresState = func(*Ctx) (bool, error) { return false, nil }
	t.Cleanup(func() {
		findPythonCheckpointStore = restoreFind
		migratePythonCheckpoints = restoreMigrate
		askPythonCheckpointConsent = restoreAsk
		probeExistingCheckpointTarget = restoreTarget
		probeCheckpointMigrationMarker = restoreMarker
		probeCheckpointTargetIdentity = restoreIdentity
		hasExistingPostgresState = restorePostgresState
	})
	return asked, migrated
}

func TestPythonCheckpointConsent_NoStoreDoesNotAsk(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	asked, migrated := swapPythonCheckpointHooks(t, "", nil)
	note, err := applyPythonCheckpointMigrateConsent(c)
	if err != nil || note != "" {
		t.Fatalf("no store = (%q, %v), want skip", note, err)
	}
	if *asked || *migrated != 0 {
		t.Fatalf("asked=%v migrated=%d, want neither", *asked, *migrated)
	}
	if c.Acked(PythonCheckpointDeclinedID) || c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("missing store must not record a consent ack")
	}
}

func TestPythonCheckpointExplicitBinaryOverrideFailsIfMissing(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	t.Setenv(pythonCheckpointBinEnv, filepath.Join(t.TempDir(), "missing-python-checkpoint-migrate"))
	if _, err := runPythonCheckpointMigrate(c, c.Home, "postgresql://test@127.0.0.1:5432/decepticon_quantum"); err == nil || !strings.Contains(err.Error(), "not installed") {
		t.Fatalf("missing binary = %v", err)
	}
}

func TestPythonCheckpointPreflightKeepsHelperOutputPrivate(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX synthetic helper")
	}
	c := newTestCtx(t, map[string]string{}, true)
	bin := filepath.Join(t.TempDir(), "python_checkpoint_migrate")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n[ \"$1\" = preflight ] || exit 8\nprintf 'private-synthetic-value' >&2\nexit 4\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv(pythonCheckpointBinEnv, bin)
	err := preflightPythonCheckpointSource(c, c.Home)
	if err == nil || !strings.Contains(err.Error(), "before target creation") || strings.Contains(err.Error(), "private-synthetic-value") {
		t.Fatalf("preflight rejection = %v", err)
	}
}

func TestPythonCheckpointMissingJournalKeyStopsBeforePostgres(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX synthetic helper")
	}
	for _, tc := range []struct {
		key  string
		want string
	}{
		{"QUANTUM_STORE_JOURNAL_KEY_HEX", "Store journal key"},
		{"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX", "assistant journal key"},
		{"QUANTUM_CRON_AUTH_KEY_HEX", "cron authentication key"},
	} {
		t.Run(tc.key, func(t *testing.T) {
			c := newTestCtx(t, map[string]string{
				"QUANTUM_STORE_JOURNAL_KEY_HEX":     strings.Repeat("1", 64),
				"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": strings.Repeat("2", 64),
				"QUANTUM_CRON_AUTH_KEY_HEX":         strings.Repeat("3", 64),
			}, false)
			source := seedPythonStore(t, c.Home)
			bin := filepath.Join(c.Home, "accept-preflight")
			if err := os.WriteFile(bin, []byte("#!/bin/sh\n[ \"$1\" = preflight ] || exit 8\nexit 0\n"), 0o700); err != nil {
				t.Fatal(err)
			}
			t.Setenv(pythonCheckpointBinEnv, bin)
			delete(c.Env, tc.key)
			if err := migratePythonCheckpointsLive(c, source); err == nil ||
				!strings.Contains(err.Error(), "before target creation") ||
				!strings.Contains(err.Error(), tc.want) {
				t.Fatalf("missing %s rejection = %v", tc.key, err)
			}
		})
	}
}

func TestCheckpointContainerArgsUseReleaseImageAndReadOnlySource(t *testing.T) {
	t.Setenv("DECEPTICON_STACK_NAME", "migration-test")
	key := strings.Repeat("a", 64)
	c := newTestCtx(t, map[string]string{"DECEPTICON_VERSION": "3.0.0-rc.1", "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": key}, true)
	args, err := checkpointContainerArgs(c, c.Home, "postgresql://decepticon:synthetic@127.0.0.1:55434/decepticon_quantum")
	if err != nil {
		t.Fatal(err)
	}
	joined := strings.Join(args, " ")
	for _, want := range []string{
		"--network container:decepticon-migration-test-postgres",
		"--env QUANTUM_STORE_JOURNAL_KEY_HEX",
		"type=bind,src=" + c.Home + ",dst=/source,readonly",
		"--env QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
		"--env QUANTUM_CRON_AUTH_KEY_HEX",
		"ghcr.io/bittersecurity/decepticon-quantum-agent:3.0.0-rc.1",
		"migrate /source postgresql://decepticon:synthetic@127.0.0.1:5432/decepticon_quantum",
	} {
		if !strings.Contains(joined, want) {
			t.Fatalf("container command missing %q: %s", want, joined)
		}
	}
	if strings.Contains(joined, key) {
		t.Fatal("container arguments exposed assistant journal key")
	}
	verifyArgs, err := checkpointContainerArgsForAction(c, "verify", c.Home, "postgresql://decepticon:synthetic@127.0.0.1:55434/decepticon_quantum")
	if err != nil {
		t.Fatal(err)
	}
	verifyCommand := strings.Join(verifyArgs, " ")
	if !strings.Contains(verifyCommand, "verify /source postgresql://decepticon:synthetic@127.0.0.1:5432/decepticon_quantum") || !strings.Contains(verifyCommand, "dst=/source,readonly") {
		t.Fatalf("verification did not mount the original store read-only: %s", verifyCommand)
	}
	preflightArgs, err := checkpointPreflightContainerArgs(c, "volume:synthetic-v2-checkpoints")
	if err != nil {
		t.Fatal(err)
	}
	preflightCommand := strings.Join(preflightArgs, " ")
	for _, want := range []string{
		"--network none", "type=volume,src=synthetic-v2-checkpoints,dst=/source,readonly",
		"ghcr.io/bittersecurity/decepticon-quantum-agent:3.0.0-rc.1 preflight /source",
	} {
		if !strings.Contains(preflightCommand, want) {
			t.Fatalf("preflight command missing %q: %s", want, preflightCommand)
		}
	}
	if strings.Contains(preflightCommand, "QUANTUM_") || strings.Contains(preflightCommand, key) {
		t.Fatalf("preflight command exposed migration secrets: %s", preflightCommand)
	}
}

func TestPythonCheckpointConsent_NonTTYRequiresCommand(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, false)
	store := seedPythonStore(t, c.Home)
	asked, migrated := swapPythonCheckpointHooks(t, store, nil)
	if _, err := applyPythonCheckpointMigrateConsent(c); err == nil || !strings.Contains(err.Error(), "decepticon migrate") {
		t.Fatalf("non-TTY migrate = %v", err)
	}
	if *asked || *migrated != 0 {
		t.Fatalf("non-TTY asked=%v migrated=%d", *asked, *migrated)
	}
	if c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("non-TTY start recorded a decline")
	}
}

func TestPythonCheckpointConsent_NoKeepsOriginals(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	before, err := os.ReadFile(filepath.Join(store, ".langgraph_ops.pckl"))
	if err != nil {
		t.Fatal(err)
	}
	asked, migrated := swapPythonCheckpointHooks(t, store, nil)
	note, err := applyPythonCheckpointMigrateConsent(c)
	if err != nil {
		t.Fatal(err)
	}
	if !*asked {
		t.Fatal("TTY start did not ask")
	}
	if *migrated != 0 {
		t.Fatal("No still ran migrate")
	}
	if !strings.Contains(note, "Originals stay readable") {
		t.Fatalf("note = %q", note)
	}
	if !c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("No did not record the decline")
	}
	if !c.Acked(declinedTargetBindingKey("fixture-cluster", "absent", "fixture-storage")) {
		t.Fatal("No did not atomically record the target binding")
	}
	after, err := os.ReadFile(filepath.Join(store, ".langgraph_ops.pckl"))
	if err != nil {
		t.Fatal(err)
	}
	if string(after) != string(before) {
		t.Fatal("No modified the Python store")
	}
	asked2, migrated2 := swapPythonCheckpointHooks(t, store, nil)
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	if _, err := applyPythonCheckpointMigrateConsent(c); err != nil {
		t.Fatal(err)
	}
	if *asked2 || *migrated2 != 0 {
		t.Fatal("declined consent was asked again")
	}
}

func TestPythonCheckpointDecision_HistoricalDeclineNeedsTargetProvenance(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	swapPythonCheckpointHooks(t, store, nil)
	t.Setenv("DECEPTICON_HOME", c.Home)
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return true, nil }
	probeCheckpointTargetIdentity = func(*Ctx) (string, string, string, error) { return "cluster-a", "42", "storage-a", nil }
	if err := c.ack(PythonCheckpointDeclinedID); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil || !strings.Contains(err.Error(), "ambiguous") {
		t.Fatalf("historical decline with nonempty target = %v", err)
	}
	if err := c.ackChanges([]string{PythonCheckpointDeclinedID, declinedTargetBindingKey("cluster-a", "absent", "storage-a")}, nil); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(map[string]string{}); err != nil {
		t.Fatalf("bound decline after first target creation = %v", err)
	}
	probeCheckpointTargetIdentity = func(*Ctx) (string, string, string, error) { return "cluster-b", "42", "storage-a", nil }
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil || !strings.Contains(err.Error(), "differs") {
		t.Fatalf("changed Postgres cluster = %v", err)
	}
	probeCheckpointTargetIdentity = func(*Ctx) (string, string, string, error) { return "cluster-a", "42", "storage-b", nil }
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil || !strings.Contains(err.Error(), "differs") {
		t.Fatalf("changed Compose storage with copied Postgres cluster = %v", err)
	}
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return false, nil }
	if err := c.ackChanges([]string{PythonCheckpointDeclinedID}, func(key string) bool {
		return strings.HasPrefix(key, declinedTargetBindingPrefix)
	}); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(map[string]string{}); err != nil {
		t.Fatalf("historical decline with empty target = %v", err)
	}
}

func TestPythonCheckpointConsent_ExistingTargetNeedsExplicitVerifiedChoice(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	asked, migrated := swapPythonCheckpointHooks(t, store, nil)
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return true, nil }
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return true, nil }
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	if _, err := applyPythonCheckpointMigrateConsent(c); err == nil || !strings.Contains(err.Error(), "choose Yes") {
		t.Fatalf("No with target = %v", err)
	}
	if !*asked || *migrated != 0 || c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("No recorded a decline or migrated an existing target")
	}
	if err := c.ack(PythonCheckpointDeclinedID); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", c.Home)
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil || !strings.Contains(err.Error(), "conflicts") {
		t.Fatalf("startup with historical decline and target = %v", err)
	}
	if _, err := applyPythonCheckpointMigrateConsent(c); err == nil || !strings.Contains(err.Error(), "conflicts") {
		t.Fatalf("automatic review of historical decline = %v", err)
	}
	askPythonCheckpointConsent = func() (bool, error) { return true, nil }
	if _, err := applyPythonCheckpointMigrateConsentWithReview(c, true); err != nil {
		t.Fatalf("explicit Yes verification = %v", err)
	}
	if *migrated != 1 || !c.Acked(PythonCheckpointMigratedID) || c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("verified explicit choice did not replace declined ack")
	}
	if !ackRecorded(t, c.Home, PythonCheckpointMigratedID) || ackRecorded(t, c.Home, PythonCheckpointDeclinedID) {
		t.Fatal("repaired acknowledgment did not persist")
	}
}

func TestPythonCheckpointConsent_UnverifiedTargetCannotBeAcknowledged(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	_, migrated := swapPythonCheckpointHooks(t, store, errors.New("target receipt mismatch"))
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return true, nil }
	askPythonCheckpointConsent = func() (bool, error) { return true, nil }
	if _, err := applyPythonCheckpointMigrateConsentWithReview(c, true); err == nil || !strings.Contains(err.Error(), "receipt mismatch") {
		t.Fatalf("unverified target = %v", err)
	}
	if *migrated != 1 || c.Acked(PythonCheckpointMigratedID) || c.Acked(PythonCheckpointDeclinedID) {
		t.Fatal("unverified target changed the acknowledgment")
	}
}

func TestPythonCheckpointConsent_FailedAckReplacementKeepsDecline(t *testing.T) {
	if runtime.GOOS == "windows" || os.Geteuid() == 0 {
		t.Skip("directory mode failure injection requires an unprivileged Unix user")
	}
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	_, migrated := swapPythonCheckpointHooks(t, store, nil)
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return true, nil }
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	if err := c.ack(PythonCheckpointDeclinedID); err != nil {
		t.Fatal(err)
	}
	before, err := os.ReadFile(c.ackPath)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(c.Home, 0o500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(c.Home, 0o700) })
	askPythonCheckpointConsent = func() (bool, error) { return true, nil }
	if _, err := applyPythonCheckpointMigrateConsentWithReview(c, true); err == nil || !os.IsPermission(err) {
		t.Fatalf("failed ack replacement = %v", err)
	}
	if *migrated != 1 || !c.Acked(PythonCheckpointDeclinedID) || c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("failed ack replacement changed in-memory choice")
	}
	after, err := os.ReadFile(c.ackPath)
	if err != nil || string(after) != string(before) {
		t.Fatalf("failed ack replacement changed saved choice: %v", err)
	}
}

func TestPythonCheckpointConsent_FailedBoundDeclineKeepsPriorAck(t *testing.T) {
	if runtime.GOOS == "windows" || os.Geteuid() == 0 {
		t.Skip("directory mode failure injection requires an unprivileged Unix user")
	}
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	_, migrated := swapPythonCheckpointHooks(t, store, nil)
	if err := c.ack("prior-interactive-choice"); err != nil {
		t.Fatal(err)
	}
	before, err := os.ReadFile(c.ackPath)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(c.Home, 0o500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(c.Home, 0o700) })
	if _, err := applyPythonCheckpointMigrateConsent(c); err == nil || !os.IsPermission(err) {
		t.Fatalf("failed bound decline = %v", err)
	}
	if *migrated != 0 || c.Acked(PythonCheckpointDeclinedID) || hasDeclinedTargetBinding(c) {
		t.Fatal("failed No choice changed in-memory decision")
	}
	after, err := os.ReadFile(c.ackPath)
	if err != nil || string(after) != string(before) {
		t.Fatalf("failed No choice changed saved acknowledgments: %v", err)
	}
}

func TestPythonCheckpointConsent_YesMigratesThenAcks(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	asked, migrated := swapPythonCheckpointHooks(t, store, nil)
	askPythonCheckpointConsent = func() (bool, error) {
		*asked = true
		return true, nil
	}
	note, err := applyPythonCheckpointMigrateConsent(c)
	if err != nil {
		t.Fatal(err)
	}
	if !*asked || *migrated != 1 {
		t.Fatalf("asked=%v migrated=%d, want one migrate", *asked, *migrated)
	}
	if !strings.Contains(note, "Verified threads can resume") {
		t.Fatalf("note = %q", note)
	}
	if !c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("Yes did not record the migrate ack")
	}
}

func TestPythonCheckpointConsent_YesFailureDoesNotAck(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	asked, migrated := swapPythonCheckpointHooks(t, store, os.ErrPermission)
	askPythonCheckpointConsent = func() (bool, error) {
		*asked = true
		return true, nil
	}
	if _, err := applyPythonCheckpointMigrateConsent(c); err == nil {
		t.Fatal("failed migrate returned nil")
	}
	if !*asked || *migrated != 1 {
		t.Fatalf("asked=%v migrated=%d", *asked, *migrated)
	}
	if c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("failed migrate recorded success")
	}
}

func TestPythonCheckpointConsent_AbortDoesNotAck(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	store := seedPythonStore(t, c.Home)
	asked, migrated := swapPythonCheckpointHooks(t, store, nil)
	askPythonCheckpointConsent = func() (bool, error) {
		*asked = true
		return false, os.ErrClosed
	}
	note, err := applyPythonCheckpointMigrateConsent(c)
	if err == nil || note != "" {
		t.Fatalf("abort = (%q, %v), want error", note, err)
	}
	if !*asked || *migrated != 0 {
		t.Fatalf("asked=%v migrated=%d", *asked, *migrated)
	}
	if c.Acked(PythonCheckpointDeclinedID) || c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("aborted prompt recorded a consent ack")
	}
}

func TestLeaveStoreCwdMovesOffHomeAndRestores(t *testing.T) {
	home := t.TempDir()
	store := seedPythonStore(t, home)
	prev, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(home); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(prev) })
	restore := leaveStoreCwd()
	got, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if samePath(t, got, home) || samePath(t, got, store) {
		t.Fatalf("cwd stayed on the store parent: %s", got)
	}
	restore()
	got, err = os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if !samePath(t, got, home) {
		t.Fatalf("cwd = %s, want %s", got, home)
	}
}

func samePath(t *testing.T, a, b string) bool {
	t.Helper()
	left, err := filepath.EvalSymlinks(a)
	if err != nil {
		t.Fatal(err)
	}
	right, err := filepath.EvalSymlinks(b)
	if err != nil {
		t.Fatal(err)
	}
	return left == right
}

func TestLooksLikePythonStore(t *testing.T) {
	home := t.TempDir()
	if found, err := looksLikePythonStore(home); err != nil || found {
		t.Fatal("empty dir counted as a store")
	}
	store := seedPythonStore(t, home)
	if found, err := looksLikePythonStore(store); err != nil || !found {
		t.Fatal("seeded store was not detected")
	}
	if dir, err := resolvePythonStore(home); err != nil || dir != store {
		t.Fatalf("parent resolve = (%q, %v)", dir, err)
	}
}

func TestPythonCheckpointCommandClearsStartGate(t *testing.T) {
	restoreTarget := probeExistingCheckpointTarget
	restoreMarker := probeCheckpointMigrationMarker
	restoreIdentity := probeCheckpointTargetIdentity
	restorePostgresState := hasExistingPostgresState
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return false, nil }
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return false, nil }
	probeCheckpointTargetIdentity = func(*Ctx) (string, string, string, error) { return "fixture-cluster", "absent", "fixture-storage", nil }
	hasExistingPostgresState = func(*Ctx) (bool, error) { return false, nil }
	t.Cleanup(func() {
		probeExistingCheckpointTarget = restoreTarget
		probeCheckpointMigrationMarker = restoreMarker
		probeCheckpointTargetIdentity = restoreIdentity
		hasExistingPostgresState = restorePostgresState
	})
	home := t.TempDir()
	envPath := filepath.Join(home, ".env")
	if err := os.WriteFile(envPath, []byte("DECEPTICON_TELEMETRY=off\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	acks, err := json.Marshal(map[string]string{TelemetryPolicyID: "acked"})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(home, ackFileName), acks, 0o600); err != nil {
		t.Fatal(err)
	}
	store := seedPythonStore(t, home)
	bin := filepath.Join(home, "python_checkpoint_migrate")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DO_NOT_TRACK", "")
	t.Setenv("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", store)
	t.Setenv(pythonCheckpointBinEnv, bin)

	restoreTTY := isInteractive
	isInteractive = func() bool { return true }
	defer func() { isInteractive = restoreTTY }()

	asked := false
	restoreAsk := askPythonCheckpointConsent
	askPythonCheckpointConsent = func() (bool, error) {
		asked = true
		return false, nil
	}
	defer func() { askPythonCheckpointConsent = restoreAsk }()

	migrated := 0
	restoreMigrate := migratePythonCheckpoints
	migratePythonCheckpoints = func(_ *Ctx, _ string) error {
		migrated++
		return nil
	}
	defer func() { migratePythonCheckpoints = restoreMigrate }()

	env, err := config.LoadEnv(envPath)
	if err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(env); err == nil || !strings.Contains(err.Error(), "decepticon migrate") {
		t.Fatalf("start gate = %v", err)
	}
	if _, err := RunPythonCheckpointMigration(env); err != nil {
		t.Fatal(err)
	}
	if !asked {
		t.Fatal("migrate command did not ask about the Python store")
	}
	if migrated != 0 {
		t.Fatal("No still invoked migrate")
	}
	if !ackRecorded(t, home, PythonCheckpointDeclinedID) {
		t.Fatal("migrate command did not record the decline")
	}
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	if err := RequirePythonCheckpointDecision(env); err != nil {
		t.Fatalf("start after explicit choice: %v", err)
	}
}

func TestFreshInstallHasNoPythonCheckpointStartGate(t *testing.T) {
	restoreMarker := probeCheckpointMigrationMarker
	restorePostgresState := hasExistingPostgresState
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return false, nil }
	hasExistingPostgresState = func(*Ctx) (bool, error) { return false, nil }
	t.Cleanup(func() {
		probeCheckpointMigrationMarker = restoreMarker
		hasExistingPostgresState = restorePostgresState
	})
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv("DECEPTICON_STACK_NAME", "fresh-gate-test")
	t.Setenv("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", "")
	old := probePythonVolume
	probePythonVolume = func(string) (bool, error) { return false, nil }
	t.Cleanup(func() { probePythonVolume = old })
	if err := RequirePythonCheckpointDecision(map[string]string{}); err != nil {
		t.Fatalf("fresh install blocked: %v", err)
	}
}

func TestPythonCheckpointDecision_MissingSourceChecksMigrationMarker(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	restoreVolume := probePythonVolume
	probePythonVolume = func(string) (bool, error) { return false, nil }
	t.Cleanup(func() { probePythonVolume = restoreVolume })
	restoreMarker := probeCheckpointMigrationMarker
	restoreTarget := probeExistingCheckpointTarget
	restorePostgresState := hasExistingPostgresState
	hasExistingPostgresState = func(*Ctx) (bool, error) { return true, nil }
	probeExistingCheckpointTarget = func(*Ctx) (bool, error) { return false, nil }
	t.Cleanup(func() {
		probeCheckpointMigrationMarker = restoreMarker
		probeExistingCheckpointTarget = restoreTarget
		hasExistingPostgresState = restorePostgresState
	})
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return false, nil }
	if err := RequirePythonCheckpointDecision(map[string]string{}); err != nil {
		t.Fatalf("fresh target without marker = %v", err)
	}
	if err := MarkAcked(home, PythonCheckpointDeclinedID); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(map[string]string{}); err != nil {
		t.Fatalf("prior decline without marker = %v", err)
	}
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return true, nil }
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil || !strings.Contains(err.Error(), "conflicts") {
		t.Fatalf("lost source with marker and decline = %v", err)
	}
	if _, err := RunPythonCheckpointMigration(map[string]string{}); err == nil || !strings.Contains(err.Error(), "unavailable") {
		t.Fatalf("lost source with marker and decline command = %v", err)
	}
	probeCheckpointMigrationMarker = func(*Ctx) (bool, error) { return false, os.ErrPermission }
	if err := RequirePythonCheckpointDecision(map[string]string{}); !errors.Is(err, os.ErrPermission) {
		t.Fatalf("unavailable Postgres was accepted: %v", err)
	}
}

func TestUnreadablePythonStoreBlocksStartAndMigrate(t *testing.T) {
	home := t.TempDir()
	loop := filepath.Join(home, "loop")
	if err := os.Symlink(loop, loop); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv(pythonCheckpointSourceEnv, loop)
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil {
		t.Fatal("start accepted an unreadable Python store")
	}
	if _, err := RunPythonCheckpointMigration(map[string]string{}); err == nil {
		t.Fatal("migrate treated an unreadable Python store as absent")
	}
}

func TestMissingExplicitPythonStoreBlocksStartAndMigrate(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv(pythonCheckpointSourceEnv, filepath.Join(home, "missing"))
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil {
		t.Fatal("start treated a missing explicit Python store as absent")
	}
	if _, err := RunPythonCheckpointMigration(map[string]string{}); err == nil {
		t.Fatal("migrate treated a missing explicit Python store as success")
	}
}

func TestPythonVolumeProbeCannotReadIsNotAbsence(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("requires Unix symlinks and sh")
	}
	store := t.TempDir()
	loop := filepath.Join(store, ".langgraph_api")
	if err := os.Symlink(loop, loop); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command("sh", "-c", pythonVolumeProbeScript, "probe", store).CombinedOutput()
	if err == nil {
		t.Fatalf("unreadable volume probe succeeded: %q", out)
	}
	if strings.TrimSpace(string(out)) == "absent" {
		t.Fatal("unreadable volume was reported absent")
	}
}

func TestIncompletePythonStoreBlocksStart(t *testing.T) {
	home := t.TempDir()
	store := filepath.Join(home, ".langgraph_api")
	if err := os.Mkdir(store, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(store, pythonStoreOpsFile), []byte("synthetic"), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv(pythonCheckpointSourceEnv, store)
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil {
		t.Fatal("start treated an incomplete Python store as absent")
	}
}

func TestPythonVolumeProbeFailureBlocksStart(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	t.Setenv(pythonCheckpointSourceEnv, "")
	old := probePythonVolume
	probePythonVolume = func(string) (bool, error) { return false, os.ErrPermission }
	t.Cleanup(func() { probePythonVolume = old })
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil {
		t.Fatal("start treated a failed volume inspection as no store")
	}
}

func TestFailedDockerVolumeListIsNotAbsence(t *testing.T) {
	bin := filepath.Join(t.TempDir(), "fake-docker")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\nexit 1\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	found, err := inspectPythonVolume(bin, "synthetic")
	if err == nil || found {
		t.Fatalf("failed Docker probe = (%v, %v), want error", found, err)
	}
}

func TestVolumeMigrationSourceUsesReadonlyMount(t *testing.T) {
	if os.Getenv("DECEPTICON_DATA_GUARD_ISOLATED") != "YES" {
		t.Skip("requires a disposable Docker volume")
	}
	volume := fmt.Sprintf("decepticon-migration-source-%d", time.Now().UnixNano())
	if out, err := exec.Command("docker", "volume", "create", volume).CombinedOutput(); err != nil {
		t.Fatalf("create disposable volume: %v: %s", err, out)
	}
	t.Cleanup(func() { _ = exec.Command("docker", "volume", "rm", volume).Run() })
	seed := func(script string) {
		t.Helper()
		if out, err := exec.Command("docker", "run", "--rm", "-v", volume+":/store", "alpine:3.20", "sh", "-c", script).CombinedOutput(); err != nil {
			t.Fatalf("seed disposable volume: %v: %s", err, out)
		}
	}
	seed("printf ops > /store/.langgraph_ops.pckl; printf one > /store/.langgraph_checkpoint.1.pckl")
	source := "volume:" + volume
	found, err := inspectPythonVolume("docker", volume)
	if err != nil || !found {
		t.Fatalf("synthetic source volume not found: %v", err)
	}
	direct, err := sourceForMigration(source, false)
	if err != nil || direct != source {
		t.Fatalf("container source = %q, %v", direct, err)
	}
	args, err := checkpointContainerArgs(&Ctx{Env: map[string]string{}}, direct, "postgresql://decepticon:synthetic@127.0.0.1:55434/decepticon_quantum")
	if err != nil || !strings.Contains(strings.Join(args, " "), "type=volume,src="+volume+",dst=/source,readonly") {
		t.Fatalf("container source mount = %v, %v", args, err)
	}
	if _, err := sourceForMigration(source, true); err == nil {
		t.Fatal("external migrator accepted a Docker volume without a consistent source")
	}
}

func TestRegistryDoesNotMigratePythonCheckpointsOnStart(t *testing.T) {
	for _, step := range Registry() {
		if step.ID == PythonCheckpointMigratedID {
			t.Fatal("Python checkpoint migration must require the explicit migrate command")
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

func TestCorruptAcknowledgmentsBlockStartAndMigrate(t *testing.T) {
	home := t.TempDir()
	t.Setenv("DECEPTICON_HOME", home)
	ackPath := filepath.Join(home, ackFileName)
	if err := os.WriteFile(ackPath, []byte("{broken"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := RunAll(map[string]string{}); err == nil {
		t.Fatal("start accepted corrupt migration acknowledgments")
	}
	if err := RequirePythonCheckpointDecision(map[string]string{}); err == nil {
		t.Fatal("checkpoint decision accepted corrupt acknowledgments")
	}
	if _, err := RunPythonCheckpointMigration(map[string]string{}); err == nil {
		t.Fatal("migrate accepted corrupt acknowledgments")
	}
	if err := MarkAcked(home, PythonCheckpointMigratedID); err == nil {
		t.Fatal("MarkAcked replaced corrupt acknowledgments")
	}
	after, err := os.ReadFile(ackPath)
	if err != nil || string(after) != "{broken" {
		t.Fatalf("corrupt record changed: %q, %v", after, err)
	}
}

func TestFailedAckDoesNotClaimSuccessInMemory(t *testing.T) {
	c := newTestCtx(t, map[string]string{}, true)
	c.ackPath = filepath.Join(c.Home, "blocked", ackFileName)
	if err := os.WriteFile(filepath.Join(c.Home, "blocked"), []byte("not a directory"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := c.ack(PythonCheckpointMigratedID); err == nil {
		t.Fatal("ack unexpectedly succeeded")
	}
	if c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("failed disk write claimed migration success in memory")
	}
}

func TestRunningContainerMountMatchesParentOfPythonStore(t *testing.T) {
	parent := t.TempDir()
	store := filepath.Join(parent, ".langgraph_api")
	if err := os.Mkdir(store, 0o700); err != nil {
		t.Fatal(err)
	}
	sibling := filepath.Join(parent, "other")
	if err := os.Mkdir(sibling, 0o700); err != nil {
		t.Fatal(err)
	}
	matches := func(mount dockerSourceMount, source string) bool {
		t.Helper()
		match, err := mount.usesSource(source)
		if err != nil {
			t.Fatal(err)
		}
		return match
	}
	if !matches(dockerSourceMount{Type: "bind", Source: parent}, store) {
		t.Fatal("running container with parent bind mount was missed")
	}
	if !matches(dockerSourceMount{Type: "bind", Source: store}, store) {
		t.Fatal("running container with exact bind mount was missed")
	}
	if matches(dockerSourceMount{Type: "bind", Source: sibling}, store) {
		t.Fatal("sibling bind mount matched Python store")
	}
	if !matches(dockerSourceMount{Type: "volume", Name: "old-store"}, "volume:old-store") {
		t.Fatal("running container with named volume was missed")
	}
	if matches(dockerSourceMount{Type: "volume", Name: "other"}, "volume:old-store") {
		t.Fatal("different named volume matched Python store")
	}
	alias := filepath.Join(t.TempDir(), "linked-store")
	if err := os.Symlink(store, alias); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	if !matches(dockerSourceMount{Type: "bind", Source: parent}, alias) {
		t.Fatal("canonical parent bind mount missed a symlinked source")
	}
	if _, err := (dockerSourceMount{Type: "bind", Source: parent}).usesSource(filepath.Join(parent, "missing")); err == nil {
		t.Fatal("missing source was treated as a safe non-match")
	}
}
