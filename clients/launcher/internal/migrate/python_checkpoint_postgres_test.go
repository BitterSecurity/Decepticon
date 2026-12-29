package migrate

import (
	"context"
	"encoding/hex"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
)

func TestPythonCheckpointFailurePreservesTargetAndSource(t *testing.T) {
	c := startIsolatedPostgres(t)
	_, targetURI, err := quantumURIs(c)
	if err != nil {
		t.Fatal(err)
	}
	source := seedPythonStore(t, c.Home)
	before := map[string]string{}
	for _, name := range []string{pythonStoreOpsFile, ".langgraph_checkpoint.1.pckl"} {
		data, err := os.ReadFile(filepath.Join(source, name))
		if err != nil {
			t.Fatal(err)
		}
		before[name] = string(data)
	}
	ready := filepath.Join(c.Home, "ready")
	proceed := filepath.Join(c.Home, "proceed")
	bin := filepath.Join(c.Home, "fail-migration")
	script := fmt.Sprintf("#!/bin/sh\n[ \"$1\" = preflight ] && exit 0\n[ \"$1\" = migrate ] || exit 8\ntouch %q\nwhile [ ! -f %q ]; do sleep 0.1; done\nexit 4\n", ready, proceed)
	if err := os.WriteFile(bin, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv(pythonCheckpointBinEnv, bin)
	done := make(chan error, 1)
	go func() { done <- migratePythonCheckpointsLive(c, source) }()
	finished := false
	defer func() {
		_ = os.WriteFile(proceed, nil, 0o600)
		if !finished {
			<-done
		}
	}()
	deadline := time.Now().Add(10 * time.Second)
	for {
		if _, err := os.Stat(ready); err == nil {
			break
		}
		select {
		case early := <-done:
			finished = true
			t.Fatalf("migrator exited before import started: %v", early)
		default:
		}
		if time.Now().After(deadline) {
			t.Fatal("migrator did not start")
		}
		time.Sleep(50 * time.Millisecond)
	}
	ctx := context.Background()
	target, err := pgx.Connect(ctx, targetURI)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := target.Exec(ctx, "CREATE TABLE public.concurrent_record (id integer PRIMARY KEY)"); err != nil {
		t.Fatal(err)
	}
	if _, err := target.Exec(ctx, "INSERT INTO public.concurrent_record VALUES (7)"); err != nil {
		t.Fatal(err)
	}
	target.Close(ctx)
	if err := os.WriteFile(proceed, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := <-done; err == nil {
		t.Error("failed migration reported success")
	}
	finished = true
	if _, err := prepareQuantumTarget(c); err == nil {
		t.Error("retry accepted existing target")
	}
	target, err = pgx.Connect(ctx, targetURI)
	if err != nil {
		t.Fatalf("failed migration removed target database: %v", err)
	}
	var idValue int
	if err := target.QueryRow(ctx, "SELECT id FROM public.concurrent_record").Scan(&idValue); err != nil || idValue != 7 {
		t.Errorf("concurrent record after failure: id=%d err=%v", idValue, err)
	}
	for name, original := range before {
		after, err := os.ReadFile(filepath.Join(source, name))
		if err != nil || string(after) != original {
			t.Errorf("source %s changed after failure: %v", name, err)
		}
	}
	if _, err := target.Exec(ctx, "DELETE FROM public.concurrent_record"); err != nil {
		t.Fatal(err)
	}
	target.Close(ctx)
	if _, err := prepareQuantumTarget(c); err == nil {
		t.Error("existing database with an empty table was accepted")
	}
	target, err = pgx.Connect(ctx, targetURI)
	if err != nil {
		t.Fatal(err)
	}
	defer target.Close(ctx)
	var exists bool
	if err := target.QueryRow(ctx, "SELECT to_regclass('public.concurrent_record') IS NOT NULL").Scan(&exists); err != nil || !exists {
		t.Errorf("existing empty table was deleted: exists=%v err=%v", exists, err)
	}
}

func TestFailedPreflightDoesNotCreateQuantumTarget(t *testing.T) {
	c := startIsolatedPostgres(t)
	source := seedPythonStore(t, c.Home)
	before, err := os.ReadFile(filepath.Join(source, pythonStoreOpsFile))
	if err != nil {
		t.Fatal(err)
	}
	bin := filepath.Join(c.Home, "refuse-preflight")
	if err := os.WriteFile(bin, []byte("#!/bin/sh\n[ \"$1\" = preflight ] || exit 8\nprintf 'private-synthetic-value' >&2\nexit 4\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv(pythonCheckpointBinEnv, bin)
	if err := migratePythonCheckpointsLive(c, source); err == nil || !strings.Contains(err.Error(), "before target creation") || strings.Contains(err.Error(), "private-synthetic-value") {
		t.Fatalf("preflight rejection = %v", err)
	}
	exists, _, err := quantumTargetExists(c)
	if err != nil || exists {
		t.Fatalf("failed preflight created Quantum database: exists=%v err=%v", exists, err)
	}
	after, err := os.ReadFile(filepath.Join(source, pythonStoreOpsFile))
	if err != nil || string(after) != string(before) {
		t.Fatalf("failed preflight changed SOURCE: %v", err)
	}
}

func startIsolatedPostgres(t *testing.T) *Ctx {
	t.Helper()
	if os.Getenv("DECEPTICON_DATA_GUARD_ISOLATED") != "YES" {
		t.Skip("set DECEPTICON_DATA_GUARD_ISOLATED=YES for disposable Postgres")
	}
	out, err := exec.Command("docker", "run", "-d", "-p", "127.0.0.1::5432",
		"-e", "POSTGRES_USER=decepticon", "-e", "POSTGRES_PASSWORD=synthetic-only",
		"-e", "POSTGRES_DB=litellm", "postgres:16-alpine").Output()
	if err != nil {
		if exit, ok := err.(*exec.ExitError); ok {
			t.Fatalf("start test Postgres: %v: %s", err, exit.Stderr)
		}
		t.Fatalf("start test Postgres: %v", err)
	}
	id := strings.TrimSpace(string(out))
	if len(id) != 64 {
		t.Fatalf("docker run did not return one container ID: %q", id)
	}
	if _, err := hex.DecodeString(id); err != nil {
		t.Fatalf("docker run returned malformed container ID: %v", err)
	}
	t.Cleanup(func() { _ = exec.Command("docker", "rm", "-f", id).Run() })
	out, err = exec.Command("docker", "port", id, "5432/tcp").CombinedOutput()
	if err != nil {
		state, _ := exec.Command("docker", "inspect", "--format", "{{.State.Status}} exit={{.State.ExitCode}}", id).CombinedOutput()
		logs, _ := exec.Command("docker", "logs", id).CombinedOutput()
		t.Fatalf("read test Postgres port: %v: %s; state=%s; logs=%s", err, out, state, logs)
	}
	_, port, err := net.SplitHostPort(strings.TrimSpace(string(out)))
	if err != nil {
		t.Fatal(err)
	}
	c := &Ctx{Home: t.TempDir(), Env: map[string]string{
		"POSTGRES_PORT": port, "POSTGRES_PASSWORD": "synthetic-only",
		"QUANTUM_STORE_JOURNAL_KEY_HEX":     strings.Repeat("1", 64),
		"QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": strings.Repeat("2", 64),
		"QUANTUM_CRON_AUTH_KEY_HEX":         strings.Repeat("3", 64),
	}}
	adminURI, _, err := quantumURIs(c)
	if err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(15 * time.Second)
	for !postgresReady(adminURI) {
		if time.Now().After(deadline) {
			t.Fatal("test Postgres did not become ready")
		}
		time.Sleep(100 * time.Millisecond)
	}
	return c
}

func TestMigratedAckWithMissingTargetBlocksStartAndMigrate(t *testing.T) {
	c := startIsolatedPostgres(t)
	t.Setenv("DECEPTICON_HOME", c.Home)
	source := seedPythonStore(t, c.Home)
	t.Setenv(pythonCheckpointSourceEnv, source)
	before := map[string]string{}
	for _, name := range []string{pythonStoreOpsFile, ".langgraph_checkpoint.1.pckl"} {
		data, err := os.ReadFile(filepath.Join(source, name))
		if err != nil {
			t.Fatal(err)
		}
		before[name] = string(data)
	}
	if err := MarkAcked(c.Home, PythonCheckpointMigratedID); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(c.Env); err == nil {
		t.Error("start accepted migrated ack with missing target database")
	}
	if _, err := RunPythonCheckpointMigration(c.Env); err == nil {
		t.Error("migrate accepted migrated ack with missing target database")
	}
	adminURI, _, err := quantumURIs(c)
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	admin, err := pgx.Connect(ctx, adminURI)
	if err != nil {
		t.Fatal(err)
	}
	defer admin.Close(ctx)
	var targetExists bool
	if err := admin.QueryRow(ctx, "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'decepticon_quantum')").Scan(&targetExists); err != nil {
		t.Fatal(err)
	}
	if targetExists {
		t.Fatal("ack verification created the missing target database")
	}
	if _, err := admin.Exec(ctx, "CREATE DATABASE decepticon_quantum"); err != nil {
		t.Fatal(err)
	}
	if err := RequirePythonCheckpointDecision(c.Env); err == nil {
		t.Error("start accepted migrated ack with an empty target database")
	}
	for name, original := range before {
		after, err := os.ReadFile(filepath.Join(source, name))
		if err != nil || string(after) != original {
			t.Errorf("source %s changed while checking ack: %v", name, err)
		}
	}
}

func TestExistingVerifiedTargetRecoversMissingAck(t *testing.T) {
	c := startIsolatedPostgres(t)
	c.ackPath = filepath.Join(c.Home, ackFileName)
	c.IsTTY = true
	source := seedPythonStore(t, c.Home)
	t.Setenv(pythonCheckpointSourceEnv, source)
	targetURI, err := prepareQuantumTarget(c)
	if err != nil {
		t.Fatal(err)
	}
	logPath := filepath.Join(c.Home, "verify-arguments")
	blocked := filepath.Join(c.Home, "block-verification")
	bin := filepath.Join(c.Home, "synthetic-verifier")
	script := fmt.Sprintf("#!/bin/sh\n[ \"$1\" = verify ] || exit 8\nprintf '%%s\\n' \"$1 $2 $3\" >> %q\n[ ! -f %q ] || exit 9\n", logPath, blocked)
	if err := os.WriteFile(bin, []byte(script), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Setenv(pythonCheckpointBinEnv, bin)
	previousAsk := askPythonCheckpointConsent
	askPythonCheckpointConsent = func() (bool, error) { return true, nil }
	t.Cleanup(func() { askPythonCheckpointConsent = previousAsk })
	if _, err := applyPythonCheckpointMigrateConsent(c); err != nil {
		t.Fatalf("existing verified target was not recoverable: %v", err)
	}
	if !c.Acked(PythonCheckpointMigratedID) {
		t.Fatal("verified target did not restore migration acknowledgment")
	}
	args, err := os.ReadFile(logPath)
	if err != nil || !strings.Contains(string(args), "verify "+source+" "+targetURI) {
		t.Fatalf("verifier arguments = %q, %v", args, err)
	}
	if err := verifyMigratedCheckpointTarget(c); err != nil {
		t.Fatalf("ack did not trust verified target: %v", err)
	}
	if err := os.WriteFile(blocked, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := verifyMigratedCheckpointTarget(c); err == nil {
		t.Fatal("ack bypassed failed target content verification")
	}
}
