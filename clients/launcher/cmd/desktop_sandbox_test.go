package cmd

import (
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestValidateDesktopSandboxMounts(t *testing.T) {
	good := []byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/workspace"}]`)
	if err := validateDesktopSandboxMounts(good, "/home/user/.decepticon/workspace/first"); err != nil {
		t.Fatal(err)
	}
	for _, data := range [][]byte{
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/second","Destination":"/workspace"}]`),
		[]byte(`[{"Source":"/home/user/.decepticon/workspace/first","Destination":"/other"}]`),
		[]byte(`not-json`),
	} {
		if err := validateDesktopSandboxMounts(data, "/home/user/.decepticon/workspace/first"); err == nil {
			t.Fatalf("accepted unsafe sandbox mounts: %s", data)
		}
	}
}

type fakeContainer struct {
	workspace string
	running   bool
}

func fakeDocker(t *testing.T, containers map[string]fakeContainer) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the docker stub is a POSIX shell script")
	}
	dir := t.TempDir()
	for name, container := range containers {
		mounts := fmt.Sprintf(`[{"Source":%q,"Destination":"/workspace"}]`, container.workspace)
		if container.workspace == "" {
			mounts = `[{"Source":"/elsewhere","Destination":"/other"}]`
		}
		if err := os.WriteFile(filepath.Join(dir, name+".mounts"), []byte(mounts), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, name+".running"), []byte(fmt.Sprint(container.running)), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	script := `#!/bin/sh
[ "$1" = inspect ] || exit 0
format=""
prev=""
for arg; do
  [ "$prev" = --format ] && format=$arg
  prev=$arg
done
name=$prev
if [ ! -f '` + dir + `'/"$name.mounts" ]; then
  echo "Error response from daemon: No such container: $name" >&2
  exit 1
fi
case "$format" in
  '{{.State.Running}}'*) printf '%s ' "$(cat '` + dir + `'/"$name.running")" ;;
esac
cat '` + dir + `'/"$name.mounts"
`
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
}

func fakeBusyThreads(t *testing.T, busyThread string) {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/threads/search" {
			http.NotFound(w, r)
			return
		}
		body, _ := io.ReadAll(r.Body)
		if !strings.Contains(string(body), `"busy"`) {
			http.Error(w, "expected a busy-status search", http.StatusBadRequest)
			return
		}
		if busyThread == "" {
			_, _ = w.Write([]byte(`[]`))
			return
		}
		_, _ = fmt.Fprintf(w, `[{"thread_id": %q}]`, busyThread)
	}))
	t.Cleanup(server.Close)
	address, err := url.Parse(server.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("LANGGRAPH_PORT", address.Port())
}

type attachFixture struct {
	home, shared, expected string
}

func newAttachFixture(t *testing.T) attachFixture {
	home := t.TempDir()
	shared := filepath.Join(home, "workspace")
	return attachFixture{home: home, shared: shared, expected: filepath.Join(shared, "decep0")}
}

func (f attachFixture) check(env map[string]string) error {
	return checkDesktopSandboxMount(env, "", f.home, "decep0", f.expected)
}

func requireMismatch(t *testing.T, err error, mentions ...string) {
	t.Helper()
	if err == nil || !strings.HasPrefix(err.Error(), "workspace_mount_mismatch:") {
		t.Fatalf("expected workspace_mount_mismatch, got %v", err)
	}
	for _, want := range mentions {
		if !strings.Contains(err.Error(), want) {
			t.Fatalf("error %q does not mention %q", err, want)
		}
	}
}

func TestAttachAcceptsSandboxOfTheEngagementOrNone(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{})
	if err := f.check(nil); err != nil {
		t.Fatalf("no sandbox yet: %v", err)
	}
	fakeDocker(t, map[string]fakeContainer{"decepticon-sandbox": {workspace: f.expected, running: true}})
	if err := f.check(nil); err != nil {
		t.Fatalf("sandbox already bound to the engagement: %v", err)
	}
}

func TestAttachRefusesSandboxWithoutWorkspaceMount(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{"decepticon-sandbox": {running: true}})
	if err := f.check(nil); err == nil || !strings.HasPrefix(err.Error(), "workspace_mount_missing:") {
		t.Fatalf("expected workspace_mount_missing, got %v", err)
	}
}

func TestAttachRecoversSandboxMountingSharedWorkspace(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox": {workspace: f.shared, running: true},
	})
	if err := f.check(nil); err != nil {
		t.Fatalf("a sandbox started outside the launcher must be recreated for the engagement, got %v", err)
	}
}

func TestAttachRecoversSharedWorkspaceWhenLangGraphIsIdle(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox":   {workspace: f.shared, running: true},
		"decepticon-langgraph": {workspace: f.shared, running: true},
	})
	fakeBusyThreads(t, "")
	if err := f.check(nil); err != nil {
		t.Fatalf("idle stack on the shared workspace must be recovered, got %v", err)
	}
}

func TestAttachRefusesSharedWorkspaceWithActiveRun(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox":   {workspace: f.shared, running: true},
		"decepticon-langgraph": {workspace: f.shared, running: true},
	})
	thread := "01a16679-e6af-4d09-a238-57ae6af4e79c"
	fakeBusyThreads(t, thread)
	requireMismatch(t, f.check(nil), f.shared, f.expected, "started outside the launcher",
		"decepticon cancel "+thread, "decepticon attach decep0")
}

func TestAttachRefusesSharedWorkspaceWhenRunsCannotBeChecked(t *testing.T) {
	f := newAttachFixture(t)
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox":   {workspace: f.shared, running: true},
		"decepticon-langgraph": {workspace: f.shared, running: true},
	})
	server := httptest.NewServer(http.NotFoundHandler())
	t.Cleanup(server.Close)
	address, err := url.Parse(server.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("LANGGRAPH_PORT", address.Port())
	requireMismatch(t, f.check(nil), f.shared, "could not confirm", "decepticon stop", "decepticon attach decep0")
}

func TestAttachRefusesSandboxOfAnotherEngagement(t *testing.T) {
	f := newAttachFixture(t)
	other := filepath.Join(f.shared, "other")
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox": {workspace: other, running: true},
	})
	requireMismatch(t, f.check(nil), other, f.expected, "decepticon stop", "decepticon attach decep0")
}

func TestAttachRefusesSharedSandboxBesideAnotherEngagementsLangGraph(t *testing.T) {
	f := newAttachFixture(t)
	other := filepath.Join(f.shared, "other")
	fakeDocker(t, map[string]fakeContainer{
		"decepticon-sandbox":   {workspace: f.shared, running: true},
		"decepticon-langgraph": {workspace: other, running: false},
	})
	requireMismatch(t, f.check(nil), "langgraph", other, f.expected, "decepticon stop")
}

func TestMountSourceMatchesWorkspaceOnWindows(t *testing.T) {
	expected := `C:\Users\Op\.decepticon\workspace\decep0`
	for _, source := range []string{
		`C:\Users\Op\.decepticon\workspace\decep0`,
		`c:\users\op\.decepticon\workspace\decep0\`,
		`C:/Users/Op/.decepticon/workspace/decep0`,
		`/run/desktop/mnt/host/c/Users/Op/.decepticon/workspace/decep0`,
		`/host_mnt/c/Users/Op/.decepticon/workspace/decep0`,
	} {
		if !mountSourceMatchesWorkspaceFor("windows", source, expected) {
			t.Errorf("%s should match %s", source, expected)
		}
	}
	for _, source := range []string{
		`C:\Users\Op\.decepticon\workspace`,
		`C:\Users\Op\.decepticon\workspace\decep1`,
		`D:\Users\Op\.decepticon\workspace\decep0`,
	} {
		if mountSourceMatchesWorkspaceFor("windows", source, expected) {
			t.Errorf("%s must not match %s", source, expected)
		}
	}
	if mountSourceMatchesWorkspaceFor("linux", "/home/Op/workspace/decep0", "/home/op/workspace/decep0") {
		t.Error("POSIX workspace paths are case-sensitive")
	}
}
