package migrate

import (
	"context"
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
	pythonStoreOpsFile           = ".langgraph_ops.pckl"
	pythonCheckpointConsentTitle = "Migrate existing Python checkpoint data automatically?"
	pythonCheckpointConsentBlurb = "Yes copies readable idle threads into Quantum Postgres and leaves the original store unchanged. Resume stays unsupported.\n\nNo starts without those threads. The original store stays readable and exportable."
)

var (
	findPythonCheckpointStore  = locatePythonCheckpointStore
	migratePythonCheckpoints   = migratePythonCheckpointsLive
	askPythonCheckpointConsent = askPythonCheckpointConsentLive
)

func applyPythonCheckpointMigrateConsent(c *Ctx) (string, error) {
	if c.Acked(PythonCheckpointMigratedID) || c.Acked(PythonCheckpointDeclinedID) {
		return "", nil
	}
	store, ok := findPythonCheckpointStore(c)
	if !ok {
		return "", nil
	}
	if !c.IsTTY {
		return "", nil
	}
	if _, err := pythonCheckpointMigrateBin(); err != nil {
		return err.Error(), nil
	}
	yes, err := askPythonCheckpointConsent()
	if err != nil {
		return "", nil
	}
	if !yes {
		if err := c.ack(PythonCheckpointDeclinedID); err != nil {
			return "", err
		}
		return "Python checkpoints were not migrated. Originals stay readable.", nil
	}
	if err := migratePythonCheckpoints(c, store); err != nil {
		return "", err
	}
	if err := c.ack(PythonCheckpointMigratedID); err != nil {
		return "", err
	}
	return "Migrated Python checkpoints into Postgres. Originals were not modified. Resume remains unsupported.", nil
}

func askPythonCheckpointConsentLive() (bool, error) {
	yes := false
	err := ui.RunField(huh.NewConfirm().Title(pythonCheckpointConsentTitle).Description(pythonCheckpointConsentBlurb).Affirmative("Yes, migrate").Negative("No, start fresh").Value(&yes))
	return yes, err
}

func locatePythonCheckpointStore(c *Ctx) (string, bool) {
	if override := strings.TrimSpace(os.Getenv(pythonCheckpointSourceEnv)); override != "" {
		dir, ok := resolvePythonStore(override)
		return dir, ok
	}
	for _, candidate := range []string{filepath.Join(c.Home, ".langgraph_api"), filepath.Join(c.Home, "langgraph_data"), filepath.Join(c.Home, "python-checkpoint-migrate", "source")} {
		if dir, ok := resolvePythonStore(candidate); ok {
			return dir, true
		}
	}
	volume := infracontrol.ComposeProjectName() + "_langgraph_data"
	if dockerVolumeHasPythonStore(volume) {
		return "volume:" + volume, true
	}
	return "", false
}

func resolvePythonStore(path string) (string, bool) {
	if looksLikePythonStore(path) {
		return path, true
	}
	nested := filepath.Join(path, ".langgraph_api")
	if looksLikePythonStore(nested) {
		return nested, true
	}
	return "", false
}

func looksLikePythonStore(dir string) bool {
	if _, err := os.Stat(filepath.Join(dir, pythonStoreOpsFile)); err != nil {
		return false
	}
	matches, err := filepath.Glob(filepath.Join(dir, ".langgraph_checkpoint.*.pckl"))
	return err == nil && len(matches) > 0
}

func dockerVolumeHasPythonStore(volume string) bool {
	engine := containerEngine()
	if engine == "" || exec.Command(engine, "volume", "inspect", volume).Run() != nil {
		return false
	}
	return exec.Command(engine, "run", "--rm", "-v", volume+":/store:ro", "alpine:3.20", "sh", "-c",
		`for d in /store /store/.langgraph_api; do test -f "$d/.langgraph_ops.pckl" || continue; set -- "$d"/.langgraph_checkpoint.*.pckl; test -f "$1" && exit 0; done; exit 1`).Run() == nil
}

func copyDockerVolume(volume, dest string) error {
	engine := containerEngine()
	if engine == "" {
		return fmt.Errorf("no container runtime to read volume %s", volume)
	}
	if err := os.MkdirAll(dest, 0o700); err != nil {
		return err
	}
	out, err := exec.Command(engine, "run", "--rm", "-v", volume+":/from:ro", "-v", dest+":/to", "alpine:3.20", "sh", "-c", "cp -a /from/. /to/").CombinedOutput()
	if err != nil {
		return fmt.Errorf("copy volume %s: %v: %s", volume, err, strings.TrimSpace(string(out)))
	}
	return nil
}

func migratePythonCheckpointsLive(c *Ctx, store string) error {
	hostStore, err := materializePythonStore(c, store)
	if err != nil {
		return err
	}
	bin, err := pythonCheckpointMigrateBin()
	if err != nil {
		return err
	}
	target, created, err := prepareQuantumTarget(c)
	if err != nil {
		return err
	}
	restore := leaveStoreCwd(hostStore)
	defer restore()
	out, runErr := exec.Command(bin, "migrate", hostStore, target).CombinedOutput()
	fail := runErr
	if fail == nil && !looksLikePythonStore(hostStore) {
		fail = fmt.Errorf("python checkpoint source disappeared during migrate")
	}
	if fail == nil {
		return nil
	}
	msg := strings.TrimSpace(string(out))
	if msg == "" {
		msg = fail.Error()
	}
	if rbErr := rollbackQuantumTarget(c, created); rbErr != nil {
		msg += "; rollback: " + rbErr.Error()
	}
	return fmt.Errorf("python_checkpoint_migrate: %s", msg)
}

func materializePythonStore(c *Ctx, store string) (string, error) {
	if strings.HasPrefix(store, "volume:") {
		volume := strings.TrimPrefix(store, "volume:")
		dest := filepath.Join(c.Home, "python-checkpoint-migrate", "source")
		if err := copyDockerVolume(volume, dest); err != nil {
			return "", err
		}
		store = dest
	}
	dir, ok := resolvePythonStore(store)
	if !ok {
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

func prepareQuantumTarget(c *Ctx) (string, bool, error) {
	if err := ensurePostgres(c); err != nil {
		return "", false, err
	}
	admin, targetURI, err := quantumURIs(c)
	if err != nil {
		return "", false, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		return "", false, fmt.Errorf("connect postgres: %w", err)
	}
	defer conn.Close(ctx)
	var exists bool
	if err := conn.QueryRow(ctx, "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)", quantumDatabaseName).Scan(&exists); err != nil {
		return "", false, err
	}
	created := false
	if !exists {
		if _, err := conn.Exec(ctx, "CREATE DATABASE "+quantumDatabaseName); err != nil {
			return "", false, fmt.Errorf("create %s: %w", quantumDatabaseName, err)
		}
		created = true
	}
	if err := clearUnusedQuantumTarget(ctx, targetURI); err != nil {
		return "", created, err
	}
	return targetURI, created, nil
}

func clearUnusedQuantumTarget(ctx context.Context, uri string) error {
	conn, err := pgx.Connect(ctx, uri)
	if err != nil {
		return err
	}
	defer conn.Close(ctx)
	if err := stopQuantumWriters(ctx, conn); err != nil {
		return err
	}
	var tables, n int
	err = conn.QueryRow(ctx, `SELECT count(*), COALESCE(sum((xpath('/row/n/text()', query_to_xml(format('select count(*) as n from %I.%I', schemaname, tablename), false, true, '')))[1]::text::int) FILTER (WHERE tablename NOT LIKE '%\_migrations' ESCAPE '\'), 0) FROM pg_tables WHERE schemaname = 'public'`).Scan(&tables, &n)
	if err != nil || tables == 0 {
		return err
	}
	if n > 0 {
		return fmt.Errorf("%s already has data; originals were left unchanged", quantumDatabaseName)
	}
	_, err = conn.Exec(ctx, "DROP SCHEMA public CASCADE; CREATE SCHEMA public")
	return err
}

func stopQuantumWriters(ctx context.Context, conn *pgx.Conn) error {
	n, err := quantumSessions(ctx, conn)
	if err != nil || n == 0 {
		return err
	}
	if engine := containerEngine(); engine != "" {
		name := "decepticon-langgraph"
		if stack := infracontrol.StackName(); stack != "" {
			name = "decepticon-" + stack + "-langgraph"
		}
		if err := exec.Command(engine, "stop", name).Run(); err != nil {
			n, err = quantumSessions(ctx, conn)
			if err != nil || n == 0 {
				return err
			}
		}
	}
	deadline := time.Now().Add(15 * time.Second)
	for time.Now().Before(deadline) {
		n, err = quantumSessions(ctx, conn)
		if err != nil || n == 0 {
			return err
		}
		time.Sleep(300 * time.Millisecond)
	}
	return fmt.Errorf("%s has another session; originals were left unchanged", quantumDatabaseName)
}

func rollbackQuantumTarget(c *Ctx, created bool) error {
	admin, targetURI, err := quantumURIs(c)
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	uri, sql := targetURI, "DROP SCHEMA public CASCADE; CREATE SCHEMA public"
	if created {
		uri, sql = admin, "DROP DATABASE IF EXISTS "+quantumDatabaseName
	}
	conn, err := pgx.Connect(ctx, uri)
	if err != nil {
		return err
	}
	defer conn.Close(ctx)
	_, err = conn.Exec(ctx, sql)
	return err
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
	if postgresReady(admin) {
		return nil
	}
	engine := containerEngine()
	if engine == "" {
		return fmt.Errorf("postgres is not reachable and no container runtime is available")
	}
	if exec.Command(engine, "start", infracontrol.ComposeProjectName()+"-postgres").Run() != nil {
		composeFile := filepath.Join(c.Home, "docker-compose.yml")
		if _, statErr := os.Stat(composeFile); statErr != nil {
			return fmt.Errorf("postgres is not reachable")
		}
		cmd := exec.Command(engine, "compose", "-p", infracontrol.ComposeProjectName(), "-f", composeFile, "--env-file", c.EnvPath, "up", "-d", "postgres")
		cmd.Dir = c.Home
		out, upErr := cmd.CombinedOutput()
		if upErr != nil {
			return fmt.Errorf("start postgres: %v: %s", upErr, strings.TrimSpace(string(out)))
		}
	}
	deadline := time.Now().Add(45 * time.Second)
	for time.Now().Before(deadline) {
		if postgresReady(admin) {
			return nil
		}
		time.Sleep(500 * time.Millisecond)
	}
	return fmt.Errorf("postgres did not become ready")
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

func leaveStoreCwd(store string) func() {
	prev, _ := os.Getwd()
	if abs, err := filepath.Abs(store); err == nil && (prev == abs || prev == filepath.Dir(abs)) {
		_ = os.Chdir(os.TempDir())
	}
	return func() { _ = os.Chdir(prev) }
}

func quantumSessions(ctx context.Context, conn *pgx.Conn) (int, error) {
	var n int
	err := conn.QueryRow(ctx, "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'").Scan(&n)
	return n, err
}
