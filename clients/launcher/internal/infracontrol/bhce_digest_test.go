package infracontrol

import (
	"os"
	"path/filepath"
	"testing"
)

func cgroupMountInfo(t *testing.T, root, mountRoot string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "mountinfo")
	fs := "cgroup2"
	if filepath.Base(root) == "memory" {
		fs = "cgroup"
	}
	line := "1 0 0:1 " + mountRoot + " " + root + " rw - " + fs + " cgroup rw\n"
	if err := os.WriteFile(path, []byte(line), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestBHCECgroupMemoryAvailable(t *testing.T) {
	dir := t.TempDir()
	membership := filepath.Join(t.TempDir(), "cgroup")
	if err := os.WriteFile(membership, []byte("0::/\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for name, value := range map[string]string{"memory.max": "2147483648\n", "memory.current": "1610612736\n"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := bhceCgroupMemoryAvailable(dir, membership, cgroupMountInfo(t, dir, "/"))
	if err != nil || got != 536870912 {
		t.Fatalf("available=%d error=%v", got, err)
	}
}

func TestBHCECgroupV1MemoryAvailable(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "memory")
	membership := filepath.Join(t.TempDir(), "cgroup")
	if err := os.WriteFile(membership, []byte("5:memory:/\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	for name, value := range map[string]string{"memory.limit_in_bytes": "2147483648\n", "memory.usage_in_bytes": "1610612736\n"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := bhceCgroupMemoryAvailable(filepath.Dir(dir), membership, cgroupMountInfo(t, dir, "/"))
	if err != nil || got != 536870912 {
		t.Fatalf("available=%d error=%v", got, err)
	}
}

func TestBHCECgroupNestedLimitAndTraversal(t *testing.T) {
	root := t.TempDir()
	for path, value := range map[string]string{
		"memory.max": "max\n", "memory.current": "0\n",
		"nested/memory.max": "1073741824\n", "nested/memory.current": "536870912\n",
	} {
		file := filepath.Join(root, path)
		if err := os.MkdirAll(filepath.Dir(file), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(file, []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	membership := filepath.Join(t.TempDir(), "cgroup")
	if err := os.WriteFile(membership, []byte("0::/nested\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	got, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/"))
	if err != nil || got != 536870912 {
		t.Fatalf("nested available=%d error=%v", got, err)
	}
	if err := os.WriteFile(membership, []byte("0::/../../escape\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/")); err == nil {
		t.Fatal("traversal accepted")
	}
}

func TestBHCECgroupMountRootMapsProcessPath(t *testing.T) {
	root := t.TempDir()
	membership := filepath.Join(t.TempDir(), "cgroup")
	if err := os.WriteFile(membership, []byte("0::/runner/work\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for path, value := range map[string]string{
		"memory.max": "max\n", "memory.current": "0\n",
		"work/memory.max": "2147483648\n", "work/memory.current": "1610612736\n",
	} {
		file := filepath.Join(root, path)
		if err := os.MkdirAll(filepath.Dir(file), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(file, []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	// The mount exposes /runner as its root, so /runner/work is root/work.
	got, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/runner"))
	if err != nil || got != 536870912 {
		t.Fatalf("mapped available=%d error=%v", got, err)
	}
	// A namespace-relative / has no proven relationship to this non-root mount.
	if err := os.WriteFile(membership, []byte("0::/\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "memory.max"), []byte("2147483648\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "memory.current"), []byte("1610612736\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/runner")); err == nil {
		t.Fatal("unmapped namespace-relative cgroup accepted")
	}
}

func TestBHCECgroupRootWithoutMemoryFiles(t *testing.T) {
	root := t.TempDir()
	membership := filepath.Join(t.TempDir(), "cgroup")
	if err := os.WriteFile(membership, []byte("0::/work\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(root, "work"), 0o700); err != nil {
		t.Fatal(err)
	}
	for name, value := range map[string]string{"memory.max": "2147483648\n", "memory.current": "1610612736\n"} {
		if err := os.WriteFile(filepath.Join(root, "work", name), []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/"))
	if err != nil || got != 536870912 {
		t.Fatalf("child available=%d error=%v", got, err)
	}
	if err := os.Remove(filepath.Join(root, "work", "memory.current")); err != nil {
		t.Fatal(err)
	}
	if _, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/")); err == nil {
		t.Fatal("incomplete child memory data accepted")
	}
	if err := os.Remove(filepath.Join(root, "work", "memory.max")); err != nil {
		t.Fatal(err)
	}
	if _, err := bhceCgroupMemoryAvailable(root, membership, cgroupMountInfo(t, root, "/")); err == nil {
		t.Fatal("unmeasured cgroup accepted")
	}
}
