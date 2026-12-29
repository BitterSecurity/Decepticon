package migrate

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"charm.land/huh/v2"
	"github.com/jackc/pgx/v5"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
)

const (
	PythonCheckpointMigratedID   = "python-checkpoint-migrate-2026-12"
	PythonCheckpointDeclinedID   = "python-checkpoint-migrate-declined-2026-12"
	pythonCheckpointSourceEnv    = "DECEPTICON_PYTHON_CHECKPOINT_SOURCE"
	pythonCheckpointBinEnv       = "PYTHON_CHECKPOINT_MIGRATE"
	quantumDatabaseName          = "decepticon_quantum"
	declinedTargetBindingPrefix  = "python-checkpoint-declined-target-2026-12:"
	pythonStoreOpsFile           = ".langgraph_ops.pckl"
	pythonCheckpointConsentTitle = "Migrate existing Python checkpoint data?"
	pythonCheckpointConsentBlurb = "Yes copies verified idle threads into Quantum Postgres and leaves the original store unchanged. Unsupported histories are refused before copying.\n\nNo starts without those threads. The original store stays readable and exportable."
)

var (
	findPythonCheckpointStore      = locatePythonCheckpointStore
	probePythonVolume              = dockerVolumeHasPythonStore
	migratePythonCheckpoints       = migratePythonCheckpointsLive
	askPythonCheckpointConsent     = askPythonCheckpointConsentLive
	probeExistingCheckpointTarget  = probeExistingCheckpointTargetLive
	probeCheckpointMigrationMarker = probeCheckpointMigrationMarkerLive
	probeCheckpointTargetIdentity  = probeCheckpointTargetIdentityLive
	hasExistingPostgresState       = hasExistingPostgresStateLive
)

func applyPythonCheckpointMigrateConsent(c *Ctx) (string, error) {
	return applyPythonCheckpointMigrateConsentWithReview(c, false)
}

func applyPythonCheckpointMigrateConsentWithReview(c *Ctx, explicit bool) (string, error) {
	if c.Acked(PythonCheckpointMigratedID) {
		return "", verifyMigratedCheckpointTarget(c)
	}
	store, err := findPythonCheckpointStore(c)
	if err != nil {
		return "", err
	}
	if c.Acked(PythonCheckpointDeclinedID) {
		exists, err := inspectDeclinedCheckpointTarget(c)
		if err != nil {
			return "", err
		}
		if !exists {
			return "", nil
		}
		if store == "" {
			return "", fmt.Errorf("original Python checkpoint store is unavailable; existing Quantum migration marker cannot be declined")
		}
		if !explicit {
			return "", fmt.Errorf("declined Python checkpoint choice conflicts with an existing Quantum target; run decepticon migrate to review it")
		}
	}
	if store == "" {
		inspect, err := hasExistingPostgresState(c)
		if err != nil || !inspect {
			return "", err
		}
		exists, err := probeCheckpointMigrationMarker(c)
		if err != nil {
			return "", err
		}
		if exists {
			return "", fmt.Errorf("original Python checkpoint store is unavailable; existing Quantum migration marker cannot be verified")
		}
		return "", nil
	}
	if !c.IsTTY {
		return "", fmt.Errorf("run decepticon migrate in an interactive terminal")
	}
	yes, err := askPythonCheckpointConsent()
	if err != nil {
		return "", fmt.Errorf("Python checkpoint migration choice: %w", err)
	}
	if !yes {
		exists, err := probeExistingCheckpointTarget(c)
		if err != nil {
			return "", err
		}
		if exists {
			return "", fmt.Errorf("Quantum checkpoint target has existing tables; choose Yes to verify it before recording a decision")
		}
		cluster, database, storage, err := probeCheckpointTargetIdentity(c)
		if err != nil {
			return "", err
		}
		if err := c.ackChanges([]string{PythonCheckpointDeclinedID, declinedTargetBindingKey(cluster, database, storage)}, func(key string) bool {
			return strings.HasPrefix(key, declinedTargetBindingPrefix)
		}); err != nil {
			return "", err
		}
		return "Python checkpoints were not migrated. Originals stay readable.", nil
	}
	if err := migratePythonCheckpoints(c, store); err != nil {
		return "", err
	}
	if err := c.ackChanges([]string{PythonCheckpointMigratedID}, func(key string) bool {
		return key == PythonCheckpointDeclinedID || strings.HasPrefix(key, declinedTargetBindingPrefix)
	}); err != nil {
		return "", err
	}
	return "Migrated and verified Python checkpoints in Postgres. Originals were not modified. Verified threads can resume.", nil
}

// RequirePythonCheckpointDecision keeps an old install from opening an empty
// Quantum history before its operator has handled the legacy store.
func RequirePythonCheckpointDecision(env map[string]string) error {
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
	return requirePythonCheckpointDecision(c)
}

func requirePythonCheckpointDecision(c *Ctx) error {
	if c.Acked(PythonCheckpointMigratedID) {
		return verifyMigratedCheckpointTarget(c)
	}
	if c.Acked(PythonCheckpointDeclinedID) {
		exists, err := inspectDeclinedCheckpointTarget(c)
		if err != nil {
			return err
		}
		if exists {
			return fmt.Errorf("declined Python checkpoint choice conflicts with an existing Quantum migration marker; run decepticon migrate to review it")
		}
		return nil
	}
	store, err := findPythonCheckpointStore(c)
	if err != nil {
		return err
	}
	if store != "" {
		return fmt.Errorf("existing Python checkpoints need an upgrade choice; run decepticon migrate")
	}
	inspect, err := hasExistingPostgresState(c)
	if err != nil || !inspect {
		return err
	}
	exists, err := probeCheckpointMigrationMarker(c)
	if err != nil {
		return err
	}
	if exists {
		return fmt.Errorf("original Python checkpoint store is unavailable; existing Quantum migration marker cannot be verified")
	}
	return nil
}

func declinedTargetBindingKey(cluster, database, storage string) string {
	return declinedTargetBindingPrefix + cluster + ":" + database + ":" + storage
}

func hasDeclinedTargetBinding(c *Ctx) bool {
	for key := range c.acks {
		if strings.HasPrefix(key, declinedTargetBindingPrefix) {
			return true
		}
	}
	return false
}

// A historical decline alone cannot distinguish a normal fresh target from
// an incomplete copy written before the migration receipt existed.
func inspectDeclinedCheckpointTarget(c *Ctx) (bool, error) {
	state, err := hasExistingPostgresState(c)
	if err != nil {
		return false, err
	}
	if !state {
		if hasDeclinedTargetBinding(c) {
			return false, fmt.Errorf("Quantum target storage recorded at the decline is unavailable; restore it before starting")
		}
		return false, nil
	}
	marker, err := probeCheckpointMigrationMarker(c)
	if err != nil || marker {
		return marker, err
	}
	populated, err := probeExistingCheckpointTarget(c)
	if err != nil {
		return false, err
	}
	if !populated && !hasDeclinedTargetBinding(c) {
		return false, nil
	}
	cluster, database, storage, err := probeCheckpointTargetIdentity(c)
	if err != nil {
		return false, err
	}
	if c.Acked(declinedTargetBindingKey(cluster, database, storage)) ||
		(database != "absent" && c.Acked(declinedTargetBindingKey(cluster, "absent", storage))) {
		return false, nil
	}
	if populated && !hasDeclinedTargetBinding(c) {
		return false, fmt.Errorf("historical decline has an ambiguous nonempty Quantum target without provenance; preserve both stores and review issue #1254 before starting")
	}
	return false, fmt.Errorf("Quantum target storage differs from the recorded decline; preserve both stores and review issue #1254 before starting")
}

// RunPythonCheckpointMigration makes the one-time upgrade an explicit launcher
// command. The source remains untouched, including when migration fails.
func RunPythonCheckpointMigration(env map[string]string) (string, error) {
	c, err := newCtx(env)
	if err != nil {
		return "", err
	}
	release, err := acquireCheckpointMigrationLock(c.Home)
	if err != nil {
		return "", err
	}
	defer release()
	c.ackLockHeld = true
	// Another launcher may have completed its decision before we acquired the
	// lock. Never act on the acknowledgment snapshot loaded by newCtx.
	if err := c.loadAcks(); err != nil {
		return "", err
	}
	return applyPythonCheckpointMigrateConsentWithReview(c, true)
}

func probeExistingCheckpointTargetLive(c *Ctx) (bool, error) {
	if err := ensurePostgres(c); err != nil {
		return false, fmt.Errorf("cannot inspect existing Quantum target: %w", err)
	}
	exists, targetURI, err := quantumTargetExists(c)
	if err != nil || !exists {
		return false, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, targetURI)
	if err != nil {
		return false, fmt.Errorf("connect Quantum target: %w", err)
	}
	defer conn.Close(ctx)
	var populated bool
	if err := conn.QueryRow(ctx, "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_tables WHERE schemaname = 'public')").Scan(&populated); err != nil {
		return false, fmt.Errorf("inspect Quantum target tables: %w", err)
	}
	return populated, nil
}

func probeCheckpointTargetIdentityLive(c *Ctx) (string, string, string, error) {
	if err := ensurePostgres(c); err != nil {
		return "", "", "", fmt.Errorf("cannot inspect Quantum target identity: %w", err)
	}
	adminURI, _, err := quantumURIs(c)
	if err != nil {
		return "", "", "", err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, adminURI)
	if err != nil {
		return "", "", "", fmt.Errorf("connect postgres for target identity: %w", err)
	}
	defer conn.Close(ctx)
	var cluster, database string
	if err := conn.QueryRow(ctx, "SELECT system_identifier::text FROM pg_control_system()").Scan(&cluster); err != nil {
		return "", "", "", fmt.Errorf("inspect Postgres system identity: %w", err)
	}
	if err := conn.QueryRow(ctx, "SELECT COALESCE((SELECT oid::text FROM pg_database WHERE datname = $1), 'absent')", quantumDatabaseName).Scan(&database); err != nil {
		return "", "", "", fmt.Errorf("inspect Quantum database identity: %w", err)
	}
	engine := containerEngine()
	if engine == "" {
		return "", "", "", fmt.Errorf("cannot inspect configured Postgres storage without a container runtime")
	}
	storage, err := postgresComposeStorage(c, engine, filepath.Join(c.Home, "docker-compose.yml"))
	if err != nil {
		return "", "", "", err
	}
	physical := storage.Source
	if storage.Kind == "volume" {
		physical = storage.Name
	}
	digest := sha256.Sum256([]byte(storage.Kind + "\x00" + physical))
	return cluster, database, hex.EncodeToString(digest[:]), nil
}

func probeCheckpointMigrationMarkerLive(c *Ctx) (bool, error) {
	if err := ensurePostgres(c); err != nil {
		return false, fmt.Errorf("cannot inspect Quantum migration marker: %w", err)
	}
	exists, targetURI, err := quantumTargetExists(c)
	if err != nil || !exists {
		return false, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, targetURI)
	if err != nil {
		return false, fmt.Errorf("connect Quantum target: %w", err)
	}
	defer conn.Close(ctx)
	var marker bool
	if err := conn.QueryRow(ctx, "SELECT to_regclass('public.decepticon_python_migration_receipt') IS NOT NULL OR to_regclass('public.decepticon_python_migration_intent') IS NOT NULL").Scan(&marker); err != nil {
		return false, fmt.Errorf("inspect Quantum migration marker: %w", err)
	}
	return marker, nil
}

// Fresh installs have neither a source nor Postgres state. Avoid starting
// Postgres before normal authentication/config validation only to seek a
// historical receipt; existing local state still needs inspection.
func hasExistingPostgresStateLive(c *Ctx) (bool, error) {
	adminURI, _, err := quantumURIs(c)
	if err != nil {
		return false, err
	}
	if postgresReady(adminURI) {
		return true, nil
	}
	if strings.TrimSpace(os.Getenv("COMPOSE_FILE")) != "" {
		return false, fmt.Errorf("cannot infer Quantum target absence with COMPOSE_FILE override; start the configured Postgres service and retry")
	}
	engine := containerEngine()
	if engine == "" {
		if _, err := os.Stat(filepath.Join(c.Home, "docker-compose.yml")); err == nil {
			return false, fmt.Errorf("cannot inspect configured Postgres storage without a container runtime")
		}
		return false, nil
	}
	composeFile := filepath.Join(c.Home, "docker-compose.yml")
	defaultName := infracontrol.ComposeProjectName() + "_postgres_data"
	if _, err := os.Stat(composeFile); err == nil {
		storage, err := postgresComposeStorage(c, engine, composeFile)
		if err != nil {
			return false, err
		}
		if storage.Kind == "volume" && storage.Name == defaultName {
			return postgresVolumeExists(engine, defaultName)
		}
		ps := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "ps", "-a", "-q", "postgres")...)
		ps.Dir = c.Home
		out, err := ps.Output()
		if err != nil {
			return false, fmt.Errorf("inspect configured Postgres container: %w", err)
		}
		ids := strings.Fields(string(out))
		if len(ids) > 1 {
			return false, fmt.Errorf("multiple configured Postgres containers; review storage before starting")
		}
		if len(ids) == 1 {
			return true, nil
		}
		if storage.Kind == "bind" {
			entries, err := os.ReadDir(storage.Source)
			if err != nil {
				if os.IsPermission(err) {
					// PGDATA is often mode 0700 and owned by the container user.
					// Its unreadability cannot establish that the target is absent.
					return true, nil
				}
				return false, fmt.Errorf("inspect configured Postgres bind storage: %w", err)
			}
			return len(entries) != 0, nil
		}
		return postgresVolumeExists(engine, storage.Name)
	}
	return postgresVolumeExists(engine, defaultName)
}

func postgresVolumeExists(engine, volume string) (bool, error) {
	out, err := exec.Command(engine, "volume", "ls", "--filter", "name="+volume, "--format", "{{.Name}}").CombinedOutput()
	if err != nil {
		return false, fmt.Errorf("inspect existing Postgres volume: %w: %s", err, strings.TrimSpace(string(out)))
	}
	for _, name := range strings.Fields(string(out)) {
		if name == volume {
			return true, nil
		}
	}
	return false, nil
}

func verifyMigratedCheckpointTarget(c *Ctx) error {
	source, err := findPythonCheckpointStore(c)
	if err != nil {
		return fmt.Errorf("cannot verify original Python checkpoints: %w", err)
	}
	if source == "" {
		return fmt.Errorf("original Python checkpoint store is unavailable; migrated acknowledgment is not sufficient")
	}
	hostSource, err := sourceForMigration(source, strings.TrimSpace(os.Getenv(pythonCheckpointBinEnv)) != "")
	if err != nil {
		return err
	}
	if err := refuseRunningSourceContainers(source); err != nil {
		return err
	}
	if err := ensurePostgres(c); err != nil {
		return fmt.Errorf("cannot verify migrated Quantum checkpoints: %w", err)
	}
	_, targetURI, err := quantumURIs(c)
	if err != nil {
		return err
	}
	out, err := runPythonCheckpointCommand(c, "verify", hostSource, targetURI)
	if err != nil {
		return fmt.Errorf("migrated Quantum checkpoint verification failed: %v: %s", err, strings.TrimSpace(string(out)))
	}
	return nil
}

func askPythonCheckpointConsentLive() (bool, error) {
	yes := false
	err := ui.RunField(huh.NewConfirm().Title(pythonCheckpointConsentTitle).Description(pythonCheckpointConsentBlurb).Affirmative("Yes, migrate").Negative("No, start fresh").Value(&yes))
	return yes, err
}

func locatePythonCheckpointStore(c *Ctx) (string, error) {
	if override := strings.TrimSpace(os.Getenv(pythonCheckpointSourceEnv)); override != "" {
		dir, err := resolvePythonStore(override)
		if err != nil {
			return "", err
		}
		if dir == "" {
			return "", fmt.Errorf("Python checkpoint source %s does not exist", override)
		}
		return dir, nil
	}
	for _, candidate := range []string{filepath.Join(c.Home, ".langgraph_api"), filepath.Join(c.Home, "langgraph_data"), filepath.Join(c.Home, "python-checkpoint-migrate", "source")} {
		dir, err := resolvePythonStore(candidate)
		if err != nil || dir != "" {
			return dir, err
		}
	}
	volume := infracontrol.ComposeProjectName() + "_langgraph_data"
	found, err := probePythonVolume(volume)
	if err != nil {
		return "", err
	}
	if found {
		return "volume:" + volume, nil
	}
	return "", nil
}

func resolvePythonStore(path string) (string, error) {
	found, err := looksLikePythonStore(path)
	if err != nil || found {
		return path, err
	}
	nested := filepath.Join(path, ".langgraph_api")
	found, err = looksLikePythonStore(nested)
	if err != nil || found {
		return nested, err
	}
	return "", nil
}

func looksLikePythonStore(dir string) (bool, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		if os.IsNotExist(err) {
			return false, nil
		}
		return false, fmt.Errorf("read Python checkpoint store %s: %w", dir, err)
	}
	ops, shard := false, false
	for _, entry := range entries {
		name := entry.Name()
		if name == pythonStoreOpsFile {
			ops = true
		}
		if strings.HasPrefix(name, ".langgraph_checkpoint.") && strings.HasSuffix(name, ".pckl") {
			shard = true
		}
	}
	if ops != shard {
		return false, fmt.Errorf("incomplete Python checkpoint store %s", dir)
	}
	return ops, nil
}

func dockerVolumeHasPythonStore(volume string) (bool, error) {
	engine := containerEngine()
	if engine == "" {
		return false, fmt.Errorf("cannot inspect Python checkpoint volume: container runtime unavailable")
	}
	return inspectPythonVolume(engine, volume)
}

const pythonVolumeProbeScript = `set -eu
root="$1"
nested=$(find "$root" -mindepth 1 -maxdepth 1 -name .langgraph_api -print)
for d in "$root" "$nested"; do
  [ -n "$d" ] || continue
  ops=$(cd "$d" && find . -mindepth 1 -maxdepth 1 -name .langgraph_ops.pckl -print)
  shard=$(cd "$d" && find . -mindepth 1 -maxdepth 1 -name '.langgraph_checkpoint.*.pckl' -print)
  if [ -n "$ops" ] && [ -n "$shard" ]; then echo found; exit 0; fi
  if [ -n "$ops" ] || [ -n "$shard" ]; then echo incomplete; exit 0; fi
done
echo absent`

func inspectPythonVolume(engine, volume string) (bool, error) {
	out, err := exec.Command(engine, "volume", "ls", "--filter", "name="+volume, "--format", "{{.Name}}").CombinedOutput()
	if err != nil {
		return false, fmt.Errorf("inspect Python checkpoint volume: %w", err)
	}
	foundVolume := false
	for _, name := range strings.Fields(string(out)) {
		if name == volume {
			foundVolume = true
		}
	}
	if !foundVolume {
		return false, nil
	}
	out, err = exec.Command(engine, "run", "--rm", "-v", volume+":/store:ro", "alpine:3.20", "sh", "-c", pythonVolumeProbeScript, "probe", "/store").CombinedOutput()
	if err != nil {
		return false, fmt.Errorf("read Python checkpoint volume: %w", err)
	}
	switch strings.TrimSpace(string(out)) {
	case "found":
		return true, nil
	case "absent":
		return false, nil
	case "incomplete":
		return false, fmt.Errorf("incomplete Python checkpoint volume %s", volume)
	default:
		return false, fmt.Errorf("unexpected Python checkpoint volume inspection result")
	}
}

func migratePythonCheckpointsLive(c *Ctx, store string) error {
	hostStore, err := sourceForMigration(store, strings.TrimSpace(os.Getenv(pythonCheckpointBinEnv)) != "")
	if err != nil {
		return err
	}
	if err := refuseRunningSourceContainers(store); err != nil {
		return err
	}
	if err := preflightPythonCheckpointSource(c, hostStore); err != nil {
		return err
	}
	if err := validateCheckpointJournalKeys(c.Env); err != nil {
		return fmt.Errorf("Python checkpoint migration credentials are invalid before target creation: %w", err)
	}
	if err := ensurePostgres(c); err != nil {
		return err
	}
	exists, existingTarget, err := quantumTargetExists(c)
	if err != nil {
		return err
	}
	if exists {
		out, verifyErr := runPythonCheckpointCommand(c, "verify", hostStore, existingTarget)
		if verifyErr != nil {
			return fmt.Errorf("existing Quantum target cannot be verified; preserve it and the original Python store: %v: %s", verifyErr, strings.TrimSpace(string(out)))
		}
		return nil
	}
	target, err := prepareQuantumTarget(c)
	if err != nil {
		return err
	}
	restore := leaveStoreCwd()
	defer restore()
	out, runErr := runPythonCheckpointMigrate(c, hostStore, target)
	fail := runErr
	if fail == nil {
		var found bool
		var checkErr error
		if strings.HasPrefix(store, "volume:") {
			found, checkErr = probePythonVolume(strings.TrimPrefix(store, "volume:"))
		} else {
			found, checkErr = looksLikePythonStore(hostStore)
		}
		if checkErr != nil {
			fail = fmt.Errorf("check Python checkpoint source after migrate: %w", checkErr)
		} else if !found {
			fail = fmt.Errorf("python checkpoint source disappeared during migrate")
		}
	}
	if fail == nil {
		return nil
	}
	msg := strings.TrimSpace(string(out))
	if msg == "" {
		msg = fail.Error()
	}
	return fmt.Errorf("python_checkpoint_migrate: %s", msg)
}

// Inspect the stopped source with the exact helper that will perform the
// import. The helper repeats this check during migrate, but doing it here
// prevents an unsupported source or missing image from leaving an empty DB.
func preflightPythonCheckpointSource(c *Ctx, source string) error {
	var cmd *exec.Cmd
	if strings.TrimSpace(os.Getenv(pythonCheckpointBinEnv)) != "" {
		bin, err := pythonCheckpointMigrateBin()
		if err != nil {
			return err
		}
		cmd = exec.Command(bin, "preflight", source)
	} else {
		engine := containerEngine()
		if engine == "" {
			return fmt.Errorf("container runtime is required for Python checkpoint migration")
		}
		args, err := checkpointPreflightContainerArgs(c, source)
		if err != nil {
			return err
		}
		cmd = exec.Command(engine, args...)
	}
	if _, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("Python checkpoint preflight failed before target creation (%v); preserve the original store, check that the selected helper image is available, and review unsupported SOURCE data privately", err)
	}
	return nil
}

// A running container can write through the legacy mount while the helper's
// read-only mount stays unchanged.
func refuseRunningSourceContainers(store string) error {
	engine := containerEngine()
	if engine == "" {
		if strings.HasPrefix(store, "volume:") {
			return fmt.Errorf("cannot check running users of Python checkpoint volume: container runtime unavailable")
		}
		return nil
	}
	out, err := exec.Command(engine, "ps", "--format", "{{.ID}}").CombinedOutput()
	if err != nil {
		return fmt.Errorf("check running users of Python checkpoint source: %w: %s", err, strings.TrimSpace(string(out)))
	}
	for _, id := range strings.Fields(string(out)) {
		mountsJSON, inspectErr := exec.Command(engine, "inspect", "--format", "{{json .Mounts}}", id).CombinedOutput()
		if inspectErr != nil {
			return fmt.Errorf("inspect running container mounts: %w: %s", inspectErr, strings.TrimSpace(string(mountsJSON)))
		}
		var mounts []dockerSourceMount
		if err := json.Unmarshal(mountsJSON, &mounts); err != nil {
			return fmt.Errorf("decode running container mounts: %w", err)
		}
		for _, mount := range mounts {
			usesSource, err := mount.usesSource(store)
			if err != nil {
				return fmt.Errorf("resolve Python checkpoint source and running mount: %w", err)
			}
			if usesSource {
				return fmt.Errorf("Python checkpoint source is mounted by a running container; stop the legacy writer before decepticon migrate")
			}
		}
	}
	return nil
}

type dockerSourceMount struct {
	Type   string `json:"Type"`
	Name   string `json:"Name"`
	Source string `json:"Source"`
}

func (mount dockerSourceMount) usesSource(store string) (bool, error) {
	if strings.HasPrefix(store, "volume:") {
		return mount.Type == "volume" && mount.Name == strings.TrimPrefix(store, "volume:"), nil
	}
	if mount.Type != "bind" && mount.Type != "volume" {
		return false, nil
	}
	absStore, err := filepath.Abs(store)
	if err != nil {
		return false, err
	}
	resolvedStore, err := filepath.EvalSymlinks(absStore)
	if err != nil {
		return false, err
	}
	mountSource := mount.Source
	if mount.Type == "bind" {
		mountSource, err = filepath.EvalSymlinks(mountSource)
		if err != nil {
			return false, err
		}
	}
	rel, err := filepath.Rel(mountSource, resolvedStore)
	if err != nil {
		return false, err
	}
	return rel != ".." && !strings.HasPrefix(rel, ".."+string(os.PathSeparator)), nil
}

func quantumTargetExists(c *Ctx) (bool, string, error) {
	adminURI, targetURI, err := quantumURIs(c)
	if err != nil {
		return false, "", err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, adminURI)
	if err != nil {
		return false, "", fmt.Errorf("connect postgres: %w", err)
	}
	defer conn.Close(ctx)
	var exists bool
	if err := conn.QueryRow(ctx, "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)", quantumDatabaseName).Scan(&exists); err != nil {
		return false, "", err
	}
	return exists, targetURI, nil
}

func sourceForMigration(store string, externalBinary bool) (string, error) {
	if strings.HasPrefix(store, "volume:") {
		if externalBinary {
			return "", fmt.Errorf("external Python checkpoint migrator cannot read a Docker volume; use the container helper")
		}
		return store, nil
	}
	dir, err := resolvePythonStore(store)
	if err != nil {
		return "", err
	}
	if dir == "" {
		return "", fmt.Errorf("SOURCE is not a stopped .langgraph_api store")
	}
	return dir, nil
}

func pythonCheckpointMigrateBin() (string, error) {
	missing := fmt.Errorf("python_checkpoint_migrate is not installed; originals were left unchanged")
	if override := strings.TrimSpace(os.Getenv(pythonCheckpointBinEnv)); override != "" {
		if _, err := os.Stat(override); err != nil {
			return "", missing
		}
		return override, nil
	}
	if path, err := exec.LookPath("python_checkpoint_migrate"); err == nil {
		return path, nil
	}
	if exe, err := os.Executable(); err == nil {
		sibling := filepath.Join(filepath.Dir(exe), "python_checkpoint_migrate")
		if _, err := os.Stat(sibling); err == nil {
			return sibling, nil
		}
	}
	return "", missing
}

func runPythonCheckpointMigrate(c *Ctx, source, target string) ([]byte, error) {
	return runPythonCheckpointCommand(c, "migrate", source, target)
}

func runPythonCheckpointCommand(c *Ctx, action, source, target string) ([]byte, error) {
	if action != "migrate" && action != "verify" {
		return nil, fmt.Errorf("invalid Python checkpoint action %q", action)
	}
	storeKey := strings.TrimSpace(c.Env["QUANTUM_STORE_JOURNAL_KEY_HEX"])
	assistantKey := strings.TrimSpace(c.Env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"])
	cronKey := strings.TrimSpace(c.Env["QUANTUM_CRON_AUTH_KEY_HEX"])
	journalEnv := func() ([]string, error) {
		if err := validateCheckpointJournalKeys(c.Env); err != nil {
			return nil, err
		}
		return append(os.Environ(),
			"QUANTUM_STORE_JOURNAL_KEY_HEX="+storeKey,
			"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX="+assistantKey,
			"QUANTUM_CRON_AUTH_KEY_HEX="+cronKey), nil
	}
	if strings.TrimSpace(os.Getenv(pythonCheckpointBinEnv)) != "" {
		bin, err := pythonCheckpointMigrateBin()
		if err != nil {
			return nil, err
		}
		processEnv, err := journalEnv()
		if err != nil {
			return nil, err
		}
		cmd := exec.Command(bin, action, source, target)
		cmd.Env = processEnv
		return cmd.CombinedOutput()
	}
	cmd, err := checkpointContainerCommandForAction(c, action, source, target)
	if err != nil {
		return nil, err
	}
	processEnv, err := journalEnv()
	if err != nil {
		return nil, err
	}
	cmd.Env = processEnv
	return cmd.CombinedOutput()
}

func validateCheckpointJournalKeys(env map[string]string) error {
	if !config.ValidStoreJournalKey(strings.TrimSpace(env["QUANTUM_STORE_JOURNAL_KEY_HEX"])) {
		return fmt.Errorf("Store journal key is missing or invalid")
	}
	if !config.ValidAssistantJournalKey(strings.TrimSpace(env["QUANTUM_ASSISTANT_JOURNAL_KEY_HEX"])) {
		return fmt.Errorf("assistant journal key is missing or invalid")
	}
	if !config.ValidCronAuthKey(strings.TrimSpace(env["QUANTUM_CRON_AUTH_KEY_HEX"])) {
		return fmt.Errorf("cron authentication key is missing or invalid")
	}
	return nil
}

func checkpointContainerCommand(c *Ctx, source, target string) (*exec.Cmd, error) {
	return checkpointContainerCommandForAction(c, "migrate", source, target)
}

func checkpointContainerCommandForAction(c *Ctx, action, source, target string) (*exec.Cmd, error) {
	engine := containerEngine()
	if engine == "" {
		return nil, fmt.Errorf("container runtime is required for Python checkpoint migration")
	}
	args, err := checkpointContainerArgsForAction(c, action, source, target)
	if err != nil {
		return nil, err
	}
	return exec.Command(engine, args...), nil
}

func checkpointContainerArgs(c *Ctx, source, target string) ([]string, error) {
	return checkpointContainerArgsForAction(c, "migrate", source, target)
}

func checkpointContainerArgsForAction(c *Ctx, action, source, target string) ([]string, error) {
	mount, err := checkpointSourceMount(source)
	if err != nil {
		return nil, err
	}
	uri, err := url.Parse(target)
	if err != nil || uri.Scheme != "postgresql" {
		return nil, fmt.Errorf("invalid Quantum Postgres target")
	}
	uri.Host = "127.0.0.1:5432"
	postgres := "decepticon"
	if stack := infracontrol.StackName(); stack != "" {
		postgres += "-" + stack
	}
	postgres += "-postgres"
	version := strings.TrimPrefix(config.Get(c.Env, "DECEPTICON_VERSION", "latest"), "v")
	image := "ghcr.io/bittersecurity/decepticon-quantum-agent:" + version
	return []string{"run", "--rm", "--network", "container:" + postgres,
		"--user", "0:0", "--mount", mount,
		"--env", "QUANTUM_STORE_JOURNAL_KEY_HEX",
		"--env", "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
		"--env", "QUANTUM_CRON_AUTH_KEY_HEX",
		"--entrypoint", "python_checkpoint_migrate", image, action, "/source", uri.String()}, nil
}

func checkpointPreflightContainerArgs(c *Ctx, source string) ([]string, error) {
	mount, err := checkpointSourceMount(source)
	if err != nil {
		return nil, err
	}
	version := strings.TrimPrefix(config.Get(c.Env, "DECEPTICON_VERSION", "latest"), "v")
	image := "ghcr.io/bittersecurity/decepticon-quantum-agent:" + version
	return []string{"run", "--rm", "--network", "none", "--user", "0:0",
		"--mount", mount, "--entrypoint", "python_checkpoint_migrate",
		image, "preflight", "/source"}, nil
}

func checkpointSourceMount(source string) (string, error) {
	if strings.HasPrefix(source, "volume:") {
		volume := strings.TrimPrefix(source, "volume:")
		if volume == "" {
			return "", fmt.Errorf("empty Python checkpoint volume")
		}
		return "type=volume,src=" + volume + ",dst=/source,readonly", nil
	}
	absSource, err := filepath.Abs(source)
	if err != nil {
		return "", err
	}
	return "type=bind,src=" + absSource + ",dst=/source,readonly", nil
}

func prepareQuantumTarget(c *Ctx) (string, error) {
	if err := ensurePostgres(c); err != nil {
		return "", err
	}
	admin, targetURI, err := quantumURIs(c)
	if err != nil {
		return "", err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		return "", fmt.Errorf("connect postgres: %w", err)
	}
	defer conn.Close(ctx)
	var exists bool
	if err := conn.QueryRow(ctx, "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)", quantumDatabaseName).Scan(&exists); err != nil {
		return "", err
	}
	if exists {
		return "", fmt.Errorf("%s already exists; migration requires a new target database", quantumDatabaseName)
	}
	if _, err := conn.Exec(ctx, "CREATE DATABASE "+quantumDatabaseName); err != nil {
		return "", fmt.Errorf("create %s: %w", quantumDatabaseName, err)
	}
	return targetURI, nil
}

func quantumURIs(c *Ctx) (admin, target string, err error) {
	port := 5432
	if p := strings.TrimSpace(config.Get(c.Env, "POSTGRES_PORT", "")); p != "" {
		n, convErr := strconv.Atoi(p)
		if convErr != nil || n <= 0 {
			return "", "", fmt.Errorf("invalid POSTGRES_PORT %q", p)
		}
		port = n
	}
	user := url.UserPassword("decepticon", config.Get(c.Env, "POSTGRES_PASSWORD", "decepticon"))
	host := net.JoinHostPort("127.0.0.1", strconv.Itoa(port))
	admin = fmt.Sprintf("postgresql://%s@%s/litellm", user.String(), host)
	target = fmt.Sprintf("postgresql://%s@%s/%s", user.String(), host, quantumDatabaseName)
	return admin, target, nil
}

func ensurePostgres(c *Ctx) error {
	admin, _, err := quantumURIs(c)
	if err != nil {
		return err
	}
	engine := containerEngine()
	if engine == "" {
		return fmt.Errorf("postgres is not reachable and no container runtime is available")
	}
	composeFile := filepath.Join(c.Home, "docker-compose.yml")
	if _, statErr := os.Stat(composeFile); statErr != nil {
		return fmt.Errorf("postgres Compose file is unavailable: %w", statErr)
	}
	storage, err := postgresComposeStorage(c, engine, composeFile)
	if err != nil {
		return err
	}
	ps := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "ps", "-a", "-q", "postgres")...)
	ps.Dir = c.Home
	idsOutput, psErr := ps.Output()
	if psErr != nil {
		return fmt.Errorf("inspect postgres Compose service: %w", psErr)
	}
	ids := strings.Fields(string(idsOutput))
	if len(ids) > 1 {
		return fmt.Errorf("multiple postgres Compose containers; review storage before migration")
	}
	if len(ids) == 1 {
		running, err := verifyPostgresComposeContainer(c, engine, composeFile, ids[0], storage)
		if err != nil {
			return err
		}
		if postgresReady(admin) {
			if !running {
				return fmt.Errorf("reachable postgres endpoint does not belong to the configured Compose container")
			}
			return verifyPostgresReadyContainer(c, engine, composeFile, ids[0])
		}
		if !running {
			start := exec.Command(engine, "start", ids[0])
			if out, startErr := start.CombinedOutput(); startErr != nil {
				return fmt.Errorf("start postgres: %v: %s", startErr, strings.TrimSpace(string(out)))
			}
		}
	} else {
		if postgresReady(admin) {
			return fmt.Errorf("reachable postgres endpoint has no container in the configured Compose project")
		}
		if err := refuseOrphanedDefaultPostgresVolume(engine, storage); err != nil {
			return err
		}
		cmd := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "up", "-d", "postgres")...)
		cmd.Dir = c.Home
		out, upErr := cmd.CombinedOutput()
		if upErr != nil {
			return fmt.Errorf("start postgres: %v: %s", upErr, strings.TrimSpace(string(out)))
		}
	}
	postStart := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "ps", "-a", "-q", "postgres")...)
	postStart.Dir = c.Home
	startedIDs, err := postStart.Output()
	started := strings.Fields(string(startedIDs))
	if err != nil || len(started) != 1 {
		return fmt.Errorf("cannot verify started postgres Compose container")
	}
	running, err := verifyPostgresComposeContainer(c, engine, composeFile, started[0], storage)
	if err != nil {
		return err
	}
	if !running {
		return fmt.Errorf("postgres Compose container did not remain running")
	}
	deadline := time.Now().Add(45 * time.Second)
	for time.Now().Before(deadline) {
		if postgresReady(admin) {
			return verifyPostgresReadyContainer(c, engine, composeFile, started[0])
		}
		time.Sleep(500 * time.Millisecond)
	}
	return fmt.Errorf("postgres did not become ready")
}

func verifyPostgresReadyContainer(c *Ctx, engine, composeFile, expectedID string) error {
	ps := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "ps", "-a", "-q", "postgres")...)
	ps.Dir = c.Home
	output, err := ps.Output()
	ids := strings.Fields(string(output))
	if err != nil || len(ids) != 1 || ids[0] != expectedID {
		return fmt.Errorf("postgres Compose container changed before migration")
	}
	storage, err := postgresComposeStorage(c, engine, composeFile)
	if err != nil {
		return err
	}
	running, err := verifyPostgresComposeContainer(c, engine, composeFile, expectedID, storage)
	if err != nil {
		return err
	}
	if !running {
		return fmt.Errorf("postgres Compose container stopped before migration")
	}
	return nil
}

func postgresComposeArgs(composeFile, envPath string, command ...string) []string {
	args := []string{"compose", "-p", infracontrol.ComposeProjectName(), "-f", composeFile, "--env-file", envPath}
	if override, ok := infracontrol.UserComposeOverrideFile(composeFile); ok {
		args = append(args, "-f", override)
	}
	return append(args, command...)
}

type postgresStorage struct {
	Kind   string
	Source string
	Name   string
}

func refuseOrphanedDefaultPostgresVolume(engine string, storage postgresStorage) error {
	// A removed Compose container can leave its old default data volume behind.
	// Starting a new bind or external volume must not hide those records.
	defaultName := infracontrol.ComposeProjectName() + "_postgres_data"
	if storage.Kind == "volume" && storage.Name == defaultName {
		return nil
	}
	listed, err := exec.Command(engine, "volume", "ls", "--format", "{{.Name}}").Output()
	if err != nil {
		return fmt.Errorf("list postgres data volumes: %w", err)
	}
	for _, name := range strings.Fields(string(listed)) {
		if name != defaultName {
			continue
		}
		inspected, err := exec.Command(engine, "volume", "inspect", defaultName).Output()
		if err != nil {
			return fmt.Errorf("verify existing postgres data volume: %w", err)
		}
		var volumes []struct {
			Name string `json:"Name"`
		}
		if err := json.Unmarshal(inspected, &volumes); err != nil || len(volumes) != 1 || volumes[0].Name != defaultName {
			return fmt.Errorf("cannot verify existing postgres data volume")
		}
		return fmt.Errorf("existing default postgres data volume %q is not configured; review storage before migration", defaultName)
	}
	return nil
}

func postgresComposeStorage(c *Ctx, engine, composeFile string) (postgresStorage, error) {
	render := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "config", "--format", "json")...)
	render.Dir = c.Home
	rendered, err := render.Output()
	if err != nil {
		return postgresStorage{}, fmt.Errorf("render postgres Compose storage: %w", err)
	}
	var model struct {
		Services map[string]struct {
			Volumes []struct {
				Type   string `json:"type"`
				Source string `json:"source"`
				Target string `json:"target"`
			} `json:"volumes"`
		} `json:"services"`
		Volumes map[string]struct {
			Name string `json:"name"`
		} `json:"volumes"`
	}
	if err := json.Unmarshal(rendered, &model); err != nil {
		return postgresStorage{}, fmt.Errorf("decode postgres Compose storage: %w", err)
	}
	const dataTarget = "/var/lib/postgresql/data"
	var storage postgresStorage
	for _, mount := range model.Services["postgres"].Volumes {
		if mount.Target == dataTarget {
			if storage.Kind != "" {
				return postgresStorage{}, fmt.Errorf("multiple postgres data mounts in Compose configuration")
			}
			storage.Kind, storage.Source = mount.Type, mount.Source
		}
	}
	switch storage.Kind {
	case "volume":
		storage.Name = model.Volumes[storage.Source].Name
		if storage.Name == "" {
			return postgresStorage{}, fmt.Errorf("postgres data volume name is unavailable")
		}
	case "bind":
		resolved, err := filepath.EvalSymlinks(storage.Source)
		if err != nil || resolved != filepath.Clean(storage.Source) {
			return postgresStorage{}, fmt.Errorf("postgres data bind path is missing or contains a symlink")
		}
	default:
		return postgresStorage{}, fmt.Errorf("missing or unsupported postgres data mount type %q", storage.Kind)
	}
	return storage, nil
}

func verifyPostgresComposeContainer(c *Ctx, engine, composeFile, id string, storage postgresStorage) (bool, error) {
	config := exec.Command(engine, postgresComposeArgs(composeFile, c.EnvPath, "config", "--hash", "postgres")...)
	config.Dir = c.Home
	output, err := config.Output()
	if err != nil {
		return false, fmt.Errorf("render postgres Compose configuration: %w", err)
	}
	fields := strings.Fields(string(output))
	if len(fields) != 2 || fields[0] != "postgres" || len(fields[1]) != 64 {
		return false, fmt.Errorf("cannot verify postgres Compose configuration hash")
	}
	if _, err := hex.DecodeString(fields[1]); err != nil {
		return false, fmt.Errorf("invalid postgres Compose configuration hash: %w", err)
	}
	output, err = exec.Command(engine, "inspect", id).Output()
	if err != nil {
		return false, fmt.Errorf("inspect postgres container: %w", err)
	}
	var containers []struct {
		Config struct {
			Labels map[string]string `json:"Labels"`
		} `json:"Config"`
		HostConfig struct {
			PortBindings map[string][]struct {
				HostIP   string `json:"HostIp"`
				HostPort string `json:"HostPort"`
			} `json:"PortBindings"`
		} `json:"HostConfig"`
		State struct {
			Running bool `json:"Running"`
		} `json:"State"`
		NetworkSettings struct {
			Ports map[string][]struct {
				HostIP   string `json:"HostIp"`
				HostPort string `json:"HostPort"`
			} `json:"Ports"`
		} `json:"NetworkSettings"`
		Mounts []struct {
			Type        string `json:"Type"`
			Name        string `json:"Name"`
			Source      string `json:"Source"`
			Destination string `json:"Destination"`
		} `json:"Mounts"`
	}
	if err := json.Unmarshal(output, &containers); err != nil || len(containers) != 1 {
		return false, fmt.Errorf("cannot verify postgres container identity")
	}
	if containers[0].Config.Labels["com.docker.compose.config-hash"] != fields[1] {
		return false, fmt.Errorf("postgres Compose configuration changed; review existing database storage before migration")
	}
	// Compose's service hash does not include the top-level named volume's
	// resolved name, so a changed external volume needs a separate comparison.
	const dataTarget = "/var/lib/postgresql/data"
	var actualType, actualName, actualSource string
	for _, mount := range containers[0].Mounts {
		if mount.Destination == dataTarget {
			if actualType != "" {
				return false, fmt.Errorf("multiple postgres data mounts on existing container")
			}
			actualType, actualName, actualSource = mount.Type, mount.Name, mount.Source
		}
	}
	if actualType != storage.Kind {
		return false, fmt.Errorf("postgres data mount type changed; review existing storage before migration")
	}
	switch storage.Kind {
	case "volume":
		if storage.Name != actualName {
			return false, fmt.Errorf("postgres data volume changed; review existing storage before migration")
		}
	case "bind":
		actualPath, err := filepath.EvalSymlinks(actualSource)
		if err != nil || actualPath != filepath.Clean(storage.Source) {
			return false, fmt.Errorf("postgres data bind path cannot be verified against the existing container")
		}
	default:
		return false, fmt.Errorf("unsupported postgres data mount type %q", storage.Kind)
	}
	admin, _, err := quantumURIs(c)
	if err != nil {
		return false, err
	}
	parsed, err := url.Parse(admin)
	if err != nil {
		return false, fmt.Errorf("parse postgres endpoint: %w", err)
	}
	bindings := containers[0].HostConfig.PortBindings["5432/tcp"]
	if containers[0].State.Running {
		bindings = containers[0].NetworkSettings.Ports["5432/tcp"]
	}
	for _, binding := range bindings {
		ip := net.ParseIP(binding.HostIP)
		if binding.HostPort == parsed.Port() && (binding.HostIP == "" || ip != nil && (ip.IsLoopback() || ip.IsUnspecified())) {
			return containers[0].State.Running, nil
		}
	}
	return false, fmt.Errorf("postgres Compose container does not expose the configured loopback port")
}

func postgresReady(admin string) bool {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		return false
	}
	defer conn.Close(ctx)
	return conn.Ping(ctx) == nil
}

func containerEngine() string {
	rt, err := containerruntime.Detect()
	if err != nil {
		return ""
	}
	if rt.EngineBin != "" {
		return rt.EngineBin
	}
	return rt.Bin
}

func leaveStoreCwd() func() {
	prev, err := os.Getwd()
	if err != nil || os.Chdir(os.TempDir()) != nil {
		return func() {}
	}
	return func() { _ = os.Chdir(prev) }
}
