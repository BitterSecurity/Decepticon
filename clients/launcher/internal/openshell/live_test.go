package openshell

import (
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

// TestLivePrepareGatewayPodman is a real-host integration check: it runs the
// actual PrepareGateway code to render the gateway TOML + export OPENSHELL_*,
// then brings up ONLY the openshell gateway service via `podman compose` using
// that output and asserts the gateway comes up healthy on the podman driver.
//
// Guarded: skips unless OPENSHELL_LIVE=1 and podman is present. Needs the repo
// docker-compose.yml, the podman user socket, and the gateway image pulled.
// Run on ra-trial:
//
//	OPENSHELL_LIVE=1 go test -run TestLivePrepareGatewayPodman -v ./internal/openshell/
func TestLivePrepareGatewayPodman(t *testing.T) {
	if os.Getenv("OPENSHELL_LIVE") != "1" {
		t.Skip("set OPENSHELL_LIVE=1 to run the live gateway integration test")
	}
	if _, err := exec.LookPath("podman"); err != nil {
		t.Skip("podman not on PATH")
	}

	repoCompose := findRepoFile(t, "docker-compose.yml")
	repoRoot := filepath.Dir(repoCompose)

	home := t.TempDir()
	// The launcher runs compose from DECEPTICON_HOME; mirror that by copying
	// the compose file in. Services it references by build context are not
	// started (we bring up only the gateway service), so a copy is enough.
	must(t, copyFile(repoCompose, filepath.Join(home, "docker-compose.yml")))
	must(t, os.WriteFile(filepath.Join(home, ".env"), nil, 0o600))

	// Detect podman exactly as the launcher does.
	rt, err := runtime.Detect()
	if err != nil || rt.Name != "podman" {
		t.Skipf("podman runtime not detected (got %q, err %v)", rt.Name, err)
	}

	// THE CODE UNDER TEST: render config + export OPENSHELL_* env.
	profile, label, err := PrepareGateway(home, rt)
	if err != nil {
		t.Fatalf("PrepareGateway: %v", err)
	}
	t.Logf("engine label=%q profile=%q", label, profile)

	// Bring up only the gateway service via the docker CLI pointed at the
	// podman socket (the proven compose-on-podman path). This verifies the
	// launcher-rendered TOML + exported OPENSHELL_* env, which is what W1
	// adds; the launcher's own compose-command selection is pre-existing.
	project := "dcp-w1-live"
	// Fixture values for compose's required (${VAR:?…}) secret interpolations.
	composeEnv := append(os.Environ(), "DOCKER_HOST=unix://"+os.Getenv("OPENSHELL_COMPUTE_SOCK"),
		"LITELLM_MASTER_KEY=live-test-fixture-master",
		"LITELLM_SALT_KEY=live-test-fixture-salt",
		"POSTGRES_PASSWORD=live-test-fixture-postgres",
		"NEO4J_PASSWORD=live-test-fixture-neo4j",
		"BHCE_POSTGRES_PASSWORD=live-test-fixture-bhce-postgres",
		"BHCE_NEO4J_PASSWORD=live-test-fixture-bhce-neo4j",
		"BHCE_DEFAULT_ADMIN_PASSWORD=live-test-fixture-bhce-admin",
		"BHCE_JWT_SIGNING_KEY=live-test-fixture-bhce-jwt")
	up := exec.Command("docker", "compose", "-p", project,
		"--profile", profile, "up", "-d", "openshell-gateway")
	up.Dir = home
	up.Env = composeEnv
	if out, err := up.CombinedOutput(); err != nil {
		t.Fatalf("compose up gateway failed: %v\n%s", err, out)
	}
	t.Cleanup(func() {
		down := exec.Command("docker", "compose", "-p", project, "--profile", profile, "down")
		down.Dir = home
		down.Env = composeEnv
		_ = down.Run()
	})

	// Health: the gateway publishes 127.0.0.1:8081 on the host (loopback
	// only), so probe /readyz from the test process itself. This also
	// verifies the same loopback-published path the host-networked
	// supervisor callback uses.
	var healthy bool
	var lastOut string
	client := &http.Client{Timeout: 3 * time.Second}
	for i := 0; i < 60; i++ {
		// /readyz returns the status JSON ({"status":"healthy",...}); /healthz
		// is an empty 200, so assert against /readyz.
		resp, err := client.Get("http://127.0.0.1:8081/readyz")
		if err == nil {
			body, _ := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
			resp.Body.Close()
			lastOut = string(body)
			if resp.StatusCode == http.StatusOK && strings.Contains(lastOut, "healthy") {
				healthy = true
				break
			}
		} else {
			lastOut = err.Error()
		}
		time.Sleep(time.Second)
	}
	if !healthy {
		logs := exec.Command("podman", "logs", "decepticon-openshell-gateway")
		logs.Env = up.Env
		lg, _ := logs.CombinedOutput()
		t.Fatalf("gateway not healthy after 30s; last probe=%q\n--- logs ---\n%s", lastOut, lg)
	}
	t.Logf("gateway healthy via 127.0.0.1:8081/readyz: %s", strings.TrimSpace(lastOut))

	// Confirm the podman compute driver connected (the launcher-rendered TOML).
	logs := exec.Command("podman", "logs", "decepticon-openshell-gateway")
	logs.Env = up.Env
	lg, _ := logs.CombinedOutput()
	if !strings.Contains(string(lg), "compute driver") || !strings.Contains(string(lg), "podman") {
		t.Errorf("gateway log does not confirm podman compute driver:\n%s", lg)
	}

	_ = repoRoot
}

func findRepoFile(t *testing.T, name string) string {
	t.Helper()
	dir, err := os.Getwd()
	if err != nil {
		t.Fatalf("getwd: %v", err)
	}
	for i := 0; i < 8; i++ {
		p := filepath.Join(dir, name)
		if _, err := os.Stat(p); err == nil {
			return p
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			break
		}
		dir = parent
	}
	t.Skipf("could not locate %s above %s", name, dir)
	return ""
}

func copyFile(src, dst string) error {
	b, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	return os.WriteFile(dst, b, 0o644)
}

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}
