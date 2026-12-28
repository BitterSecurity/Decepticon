// Package migrate runs idempotent, ordered upgrade steps at
// `decepticon start` so that already-onboarded users — who never re-run
// the onboard wizard (cmd/start.go only invokes it when .env is absent) —
// still pick up config keys and policy changes introduced by later
// releases.
//
// There are two kinds of step:
//
//   - Non-interactive (Interactive=false): a pure, self-idempotent config
//     migration. Runs on EVERY start regardless of TTY and is never
//     ack-recorded (so it keeps catching newly-added keys after each
//     update). Example: backfilling new env.example keys into an existing
//     .env.
//
//   - Interactive (Interactive=true): a one-time prompt, e.g. a consent
//     re-ask after a policy change. It is recorded in the ack store so it
//     runs at most once, and is SILENTLY SKIPPED (deferred) when stdin is
//     not a TTY — so CI / piped starts are never blocked and the next
//     interactive start reconsiders.
//
// Adding a future migration is one line: append a Step to Registry().
// That is the whole mechanism; no new wiring in start.go.
package migrate

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"

	"golang.org/x/term"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
)

// ackFileName is the JSON record of interactive migrations the user has
// already been through, stored inside DECEPTICON_HOME.
const ackFileName = ".migrations.json"

// Ctx is the shared state threaded through every step.
type Ctx struct {
	EnvPath string
	Env     map[string]string // current .env, mutated as steps write
	Home    string
	IsTTY   bool

	ackPath     string
	ackLockHeld bool
	acks        map[string]string
	syncAckDir  func(string) error // optional fault injection for a post-rename sync failure
}

// Step is one upgrade applied at start. See the package doc for the
// interactive vs non-interactive contract.
type Step struct {
	ID          string
	Description string
	Interactive bool
	// Apply performs the migration and returns a human note to surface
	// (empty for "nothing happened"). For interactive steps a nil error
	// records the ack so the step never runs again.
	Apply func(c *Ctx) (note string, err error)
}

// Indirections so tests can drive the framework without a real TTY or
// Huh prompt.
var (
	isInteractive = func() bool { return term.IsTerminal(int(os.Stdin.Fd())) }
)

// RunAll builds a real Ctx from the launcher environment and applies the
// registered steps. env is the already-loaded .env map; steps may mutate
// it so the rest of `start` sees post-migration values.
func RunAll(env map[string]string) error {
	c, err := newCtx(env)
	if err != nil {
		return err
	}
	release, err := acquireCheckpointMigrationLock(c.Home)
	if err != nil {
		return err
	}
	defer release()
	c.ackLockHeld = true
	if err := c.loadAcks(); err != nil {
		return err
	}
	Run(c, Registry())
	return nil
}

// PrepareStart keeps checkpoint decisions and all other migration acks under
// one lock until the caller has brought the target services to readiness.
func PrepareStart(env map[string]string) (func(), error) {
	c, err := newCtx(env)
	if err != nil {
		return nil, err
	}
	release, err := acquireCheckpointMigrationLock(c.Home)
	if err != nil {
		return nil, err
	}
	c.ackLockHeld = true
	if err := c.loadAcks(); err != nil {
		release()
		return nil, err
	}
	Run(c, Registry())
	if err := requirePythonCheckpointDecision(c); err != nil {
		release()
		return nil, err
	}
	return release, nil
}

func newCtx(env map[string]string) (*Ctx, error) {
	home := config.DecepticonHome()
	c := &Ctx{
		EnvPath: config.EnvPath(),
		Env:     env,
		Home:    home,
		IsTTY:   isInteractive(),
		ackPath: filepath.Join(home, ackFileName),
	}
	if err := c.loadAcks(); err != nil {
		return nil, err
	}
	return c, nil
}

// Run applies steps in order against c. Errors are surfaced as warnings
// and never abort the start flow.
func Run(c *Ctx, steps []Step) {
	for _, s := range steps {
		if s.Interactive {
			if c.Acked(s.ID) {
				continue
			}
			if !c.IsTTY {
				continue // defer to the next interactive start
			}
		}
		note, err := s.Apply(c)
		if err != nil {
			ui.Warning(fmt.Sprintf("migration %q: %v", s.ID, err))
			continue
		}
		if note != "" {
			ui.Info(note)
		}
		if s.Interactive {
			if ackErr := c.ack(s.ID); ackErr != nil {
				ui.Warning(fmt.Sprintf("could not record migration %q: %v", s.ID, ackErr))
			}
		}
	}
}

// MarkAcked records an interactive migration as already handled. The
// onboard wizard calls this for the telemetry policy so a fresh install —
// which just made the same choice in the wizard — never gets re-prompted
// at first start.
func MarkAcked(home, id string) error {
	c := &Ctx{ackPath: filepath.Join(home, ackFileName)}
	if err := c.loadAcks(); err != nil {
		return err
	}
	return c.ack(id)
}

// Acked reports whether the interactive migration id has been recorded.
func (c *Ctx) Acked(id string) bool {
	_, ok := c.acks[id]
	return ok
}

func (c *Ctx) loadAcks() error {
	c.acks = map[string]string{}
	data, err := os.ReadFile(c.ackPath)
	if err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return fmt.Errorf("read migration acknowledgments: %w", err)
	}
	if err := json.Unmarshal(data, &c.acks); err != nil {
		return fmt.Errorf("decode migration acknowledgments: %w", err)
	}
	if c.acks == nil {
		return fmt.Errorf("decode migration acknowledgments: expected an object")
	}
	for _, value := range c.acks {
		if value != "acked" {
			return fmt.Errorf("decode migration acknowledgments: invalid status")
		}
	}
	return nil
}

func (c *Ctx) ack(id string) error {
	return c.ackReplacing(id, "")
}

func (c *Ctx) ackReplacing(id, removeID string) error {
	return c.ackChanges([]string{id}, func(key string) bool { return key == removeID })
}

// ackChanges publishes every related decision in one atomic file replacement.
func (c *Ctx) ackChanges(addIDs []string, remove func(string) bool) error {
	if !c.ackLockHeld {
		release, err := acquireCheckpointMigrationLock(filepath.Dir(c.ackPath))
		if err != nil {
			return err
		}
		defer release()
		if err := c.loadAcks(); err != nil {
			return err
		}
	}
	next := make(map[string]string, len(c.acks)+len(addIDs))
	for key, value := range c.acks {
		if remove == nil || !remove(key) {
			next[key] = value
		}
	}
	for _, id := range addIDs {
		next[id] = "acked"
	}
	data, err := json.MarshalIndent(next, "", "  ")
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(c.ackPath), 0o755); err != nil {
		return err
	}
	file, err := os.CreateTemp(filepath.Dir(c.ackPath), ".migrations-*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(file.Name())
	if _, err := file.Write(data); err != nil {
		file.Close()
		return err
	}
	if err := file.Sync(); err != nil {
		file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	if err := os.Rename(file.Name(), c.ackPath); err != nil {
		return err
	}
	// Rename already made the replacement visible. Keep this process in sync
	// with that name even if syncing its directory fails.
	c.acks = next
	syncDir := syncAckParentDirectory
	if c.syncAckDir != nil {
		syncDir = c.syncAckDir
	}
	if err := syncDir(c.ackPath); err != nil {
		return fmt.Errorf("migration acknowledgment replacement is visible but its durability is unknown: %w", err)
	}
	return nil
}
