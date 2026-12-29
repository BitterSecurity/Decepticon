package migrate

import (
	"context"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
)

func TestPostgresComposeArgsPreserveUserOverride(t *testing.T) {
	home := t.TempDir()
	base := filepath.Join(home, "docker-compose.yml")
	env := filepath.Join(home, ".env")
	override := filepath.Join(home, "docker-compose.override.yml")
	want := []string{"compose", "-p", infracontrol.ComposeProjectName(), "-f", base, "--env-file", env, "up", "-d", "postgres"}
	if got := postgresComposeArgs(base, env, "up", "-d", "postgres"); !reflect.DeepEqual(got, want) {
		t.Fatalf("absent override: got %q, want %q", got, want)
	}
	if err := os.WriteFile(override, []byte("services: {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	want = []string{"compose", "-p", infracontrol.ComposeProjectName(), "-f", base, "--env-file", env, "-f", override, "up", "-d", "postgres"}
	if got := postgresComposeArgs(base, env, "up", "-d", "postgres"); !reflect.DeepEqual(got, want) {
		t.Fatalf("present override: got %q, want %q", got, want)
	}
	if err := os.WriteFile(override, []byte("services: [broken\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if got := postgresComposeArgs(base, env, "up", "-d", "postgres"); !reflect.DeepEqual(got, want) {
		t.Fatalf("malformed override must reach Compose: got %q, want %q", got, want)
	}
}

func TestEnsurePostgresRefusesChangedComposeStorage(t *testing.T) {
	if os.Getenv("DECEPTICON_DATA_GUARD_ISOLATED") != "YES" {
		t.Skip("requires disposable Docker storage")
	}
	home := t.TempDir()
	project := fmt.Sprintf("dcpgmigration%d", time.Now().UnixNano())
	t.Setenv(infracontrol.ComposeProjectEnv, project)
	t.Setenv("DECEPTICON_CONTAINER_RUNTIME", "docker")
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	listener.Close()
	base := filepath.Join(home, "docker-compose.yml")
	env := filepath.Join(home, ".env")
	override := filepath.Join(home, "docker-compose.override.yml")
	bind := filepath.Join(home, "new-bind")
	if err := os.WriteFile(env, []byte(fmt.Sprintf("POSTGRES_PORT=%d\nPOSTGRES_PASSWORD=synthetic-only\n", port)), 0o600); err != nil {
		t.Fatal(err)
	}
	compose := `services:
  postgres:
    image: postgres:16-alpine
    environment:
      POSTGRES_USER: decepticon
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}
      POSTGRES_DB: litellm
    ports:
      - "127.0.0.1:${POSTGRES_PORT}:5432"
    volumes:
      - postgres_data:/var/lib/postgresql/data
volumes:
  postgres_data:
`
	if err := os.WriteFile(base, []byte(compose), 0o600); err != nil {
		t.Fatal(err)
	}
	composeRun := func(args ...string) string {
		t.Helper()
		cmd := exec.Command("docker", postgresComposeArgs(base, env, args...)...)
		cmd.Dir = home
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("docker compose %v: %v: %s", args, err, out)
		}
		return strings.TrimSpace(string(out))
	}
	if out, err := exec.Command("docker", "volume", "inspect", project+"_postgres_data").CombinedOutput(); err == nil {
		t.Fatalf("disposable project volume already exists: %s", out)
	}
	t.Cleanup(func() {
		_ = os.Remove(override)
		cmd := exec.Command("docker", postgresComposeArgs(base, env, "down", "-v")...)
		cmd.Dir = home
		_ = cmd.Run()
		if _, err := os.Stat(bind); err == nil {
			_ = exec.Command("docker", "run", "--rm", "-u", "0", "-v", bind+":/data", "postgres:16-alpine", "sh", "-c", "find /data -mindepth 1 -depth -delete").Run()
		}
	})
	c := &Ctx{Home: home, EnvPath: env, Env: map[string]string{"POSTGRES_PORT": fmt.Sprint(port), "POSTGRES_PASSWORD": "synthetic-only"}}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("create disposable postgres: %v", err)
	}
	admin, _, err := quantumURIs(c)
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	conn, err := pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, "CREATE TABLE storage_sentinel (id integer PRIMARY KEY); INSERT INTO storage_sentinel VALUES (53)"); err != nil {
		t.Fatal(err)
	}
	conn.Close(ctx)
	composeRun("stop", "postgres")
	if err := os.Mkdir(bind, 0o700); err != nil {
		t.Fatal(err)
	}
	changed := fmt.Sprintf("services:\n  postgres:\n    volumes:\n      - %s:/var/lib/postgresql/data\n", bind)
	if err := os.WriteFile(override, []byte(changed), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "configuration changed") {
		t.Fatalf("stopped old-volume postgres accepted changed bind: %v", err)
	}
	if got := composeRun("ps", "-q", "postgres"); got != "" {
		t.Fatalf("old container was started despite storage drift: %s", got)
	}
	if _, err := os.Stat(filepath.Join(bind, "PG_VERSION")); !os.IsNotExist(err) {
		t.Fatalf("new bind received database files after refusal: %v", err)
	}
	external := project + "_external_data"
	if _, err := exec.Command("docker", "volume", "inspect", external).CombinedOutput(); err == nil {
		t.Fatalf("disposable external volume already exists: %s", external)
	}
	if out, err := exec.Command("docker", "volume", "create", external).CombinedOutput(); err != nil {
		t.Fatalf("create disposable external volume: %v: %s", err, out)
	}
	t.Cleanup(func() { _ = exec.Command("docker", "volume", "rm", external).Run() })
	externalOverride := fmt.Sprintf("volumes:\n  postgres_data:\n    external: true\n    name: %s\n", external)
	if err := os.WriteFile(override, []byte(externalOverride), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "data volume changed") {
		t.Fatalf("stopped old-volume postgres accepted changed external volume: %v", err)
	}
	link := filepath.Join(home, "linked-bind")
	if err := os.Symlink(bind, link); err == nil {
		linkedOverride := fmt.Sprintf("services:\n  postgres:\n    volumes:\n      - %s:/var/lib/postgresql/data\n", link)
		if err := os.WriteFile(override, []byte(linkedOverride), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "symlink") {
			t.Fatalf("accepted mutable symlink bind: %v", err)
		}
		if state, err := hasExistingPostgresStateLive(c); err == nil || state || !strings.Contains(err.Error(), "symlink") {
			t.Fatalf("treated symlink bind as absent storage: state=%v err=%v", state, err)
		}
	} else {
		t.Logf("symlink bind subcase unavailable: %v", err)
	}
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("restart unchanged postgres: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	var sentinel int
	if err := conn.QueryRow(ctx, "SELECT id FROM storage_sentinel").Scan(&sentinel); err != nil || sentinel != 53 {
		t.Fatalf("original database changed: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	if err := os.WriteFile(override, []byte(changed), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "configuration changed") {
		t.Fatalf("ready old-volume postgres accepted changed bind: %v", err)
	}
	t.Setenv(infracontrol.ComposeProjectEnv, project+"other")
	if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "no container") {
		t.Fatalf("accepted unrelated reachable postgres endpoint: %v", err)
	}
	t.Setenv(infracontrol.ComposeProjectEnv, project)
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if err := conn.QueryRow(ctx, "SELECT id FROM storage_sentinel").Scan(&sentinel); err != nil || sentinel != 53 {
		t.Fatalf("original database changed after refusals: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}
	composeRun("down")
	sameVolume := fmt.Sprintf("volumes:\n  postgres_data:\n    external: true\n    name: %s_postgres_data\n", project)
	if err := os.WriteFile(override, []byte(sameVolume), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("existing default volume named explicitly was refused: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if err := conn.QueryRow(ctx, "SELECT id FROM storage_sentinel").Scan(&sentinel); err != nil || sentinel != 53 {
		t.Fatalf("same named volume lost original data: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	composeRun("down")
	if err := os.WriteFile(override, []byte(changed), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err == nil || !strings.Contains(err.Error(), "existing default postgres data volume") {
		t.Fatalf("orphaned default volume was ignored for a new bind: %v", err)
	}
	if _, err := os.Stat(filepath.Join(bind, "PG_VERSION")); !os.IsNotExist(err) {
		t.Fatalf("new bind received database files after orphan refusal: %v", err)
	}
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("reopen original orphaned volume: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if err := conn.QueryRow(ctx, "SELECT id FROM storage_sentinel").Scan(&sentinel); err != nil || sentinel != 53 {
		t.Fatalf("orphaned original data changed: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	composeRun("down", "-v")
	if err := os.WriteFile(override, []byte(changed), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("fresh configured bind did not start: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, "CREATE TABLE bind_sentinel (id integer PRIMARY KEY); INSERT INTO bind_sentinel VALUES (59)"); err != nil {
		t.Fatal(err)
	}
	conn.Close(ctx)
	composeRun("stop", "postgres")
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("unchanged configured bind did not restart: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close(ctx)
	if err := conn.QueryRow(ctx, "SELECT id FROM bind_sentinel").Scan(&sentinel); err != nil || sentinel != 59 {
		t.Fatalf("configured bind data was not preserved: sentinel=%d err=%v", sentinel, err)
	}
	cluster, database, storage, err := probeCheckpointTargetIdentityLive(c)
	if err != nil {
		t.Fatalf("inspect configured bind identity: %v", err)
	}
	c.acks = map[string]string{
		PythonCheckpointDeclinedID:                           "acked",
		declinedTargetBindingKey(cluster, database, storage): "acked",
	}
	composeRun("stop", "postgres")
	if exists, err := inspectDeclinedCheckpointTarget(c); err != nil || exists {
		t.Fatalf("stopped matching bind must safely restart and accept prior decline: marker=%v err=%v", exists, err)
	}
	conn.Close(ctx)
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close(ctx)
	if err := conn.QueryRow(ctx, "SELECT id FROM bind_sentinel").Scan(&sentinel); err != nil || sentinel != 59 {
		t.Fatalf("configured bind data changed after decline gate: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	composeRun("down")
	if err := os.WriteFile(override, []byte(externalOverride), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := ensurePostgres(c); err != nil {
		t.Fatalf("fresh configured external volume did not start: %v", err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Exec(ctx, "CREATE TABLE external_sentinel (id integer PRIMARY KEY); INSERT INTO external_sentinel VALUES (61)"); err != nil {
		t.Fatal(err)
	}
	conn.Close(ctx)
	cluster, database, storage, err = probeCheckpointTargetIdentityLive(c)
	if err != nil {
		t.Fatalf("inspect configured external volume identity: %v", err)
	}
	c.acks = map[string]string{
		PythonCheckpointDeclinedID:                           "acked",
		declinedTargetBindingKey(cluster, database, storage): "acked",
	}
	composeRun("stop", "postgres")
	if exists, err := inspectDeclinedCheckpointTarget(c); err != nil || exists {
		t.Fatalf("stopped matching external volume must safely restart and accept prior decline: marker=%v err=%v", exists, err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close(ctx)
	if err := conn.QueryRow(ctx, "SELECT id FROM external_sentinel").Scan(&sentinel); err != nil || sentinel != 61 {
		t.Fatalf("configured external volume data changed after decline gate: sentinel=%d err=%v", sentinel, err)
	}
	conn.Close(ctx)
	composeRun("down")
	if err := os.Remove(override); err != nil {
		t.Fatal(err)
	}
	directBind := strings.Replace(compose, "postgres_data:/var/lib/postgresql/data", bind+":/var/lib/postgresql/data", 1)
	if err := os.WriteFile(base, []byte(directBind), 0o600); err != nil {
		t.Fatal(err)
	}
	if state, err := hasExistingPostgresStateLive(c); err != nil || !state {
		t.Fatalf("stopped direct-base bind state was missed: state=%v err=%v", state, err)
	}
	cluster, database, storage, err = probeCheckpointTargetIdentityLive(c)
	if err != nil {
		t.Fatalf("inspect direct-base bind identity: %v", err)
	}
	c.acks = map[string]string{
		PythonCheckpointDeclinedID:                           "acked",
		declinedTargetBindingKey(cluster, database, storage): "acked",
	}
	composeRun("stop", "postgres")
	if exists, err := inspectDeclinedCheckpointTarget(c); err != nil || exists {
		t.Fatalf("stopped direct-base bind must accept matching decline: marker=%v err=%v", exists, err)
	}
	conn, err = pgx.Connect(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close(ctx)
	if err := conn.QueryRow(ctx, "SELECT id FROM bind_sentinel").Scan(&sentinel); err != nil || sentinel != 59 {
		t.Fatalf("direct-base bind data changed after decline gate: sentinel=%d err=%v", sentinel, err)
	}
	if _, err := conn.Exec(ctx, "CREATE DATABASE decepticon_quantum"); err != nil {
		t.Fatal(err)
	}
	conn.Close(ctx)
	_, targetURI, err := quantumURIs(c)
	if err != nil {
		t.Fatal(err)
	}
	target, err := pgx.Connect(ctx, targetURI)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := target.Exec(ctx, "CREATE TABLE decepticon_python_migration_receipt (id integer)"); err != nil {
		t.Fatal(err)
	}
	target.Close(ctx)
	composeRun("stop", "postgres")
	c.acks = map[string]string{}
	previousFind := findPythonCheckpointStore
	findPythonCheckpointStore = func(*Ctx) (string, error) { return "", nil }
	defer func() { findPythonCheckpointStore = previousFind }()
	if err := requirePythonCheckpointDecision(c); err == nil || !strings.Contains(err.Error(), "migration marker") {
		t.Fatalf("source-missing direct-base bind with receipt marker was accepted: %v", err)
	}
	composeRun("stop", "postgres")
	missingBind := filepath.Join(home, "uncreated-bind")
	missingCompose := strings.Replace(compose, "postgres_data:/var/lib/postgresql/data", missingBind+":/var/lib/postgresql/data", 1)
	if err := os.WriteFile(base, []byte(missingCompose), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv(infracontrol.ComposeProjectEnv, project+"freshbind")
	if state, err := hasExistingPostgresStateLive(c); err == nil || state || !strings.Contains(err.Error(), "missing") {
		t.Fatalf("treated missing configured bind as absent target: state=%v err=%v", state, err)
	}
	if _, err := os.Stat(missingBind); !os.IsNotExist(err) {
		t.Fatalf("missing configured bind was created during preflight: %v", err)
	}
}
