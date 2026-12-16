package infracontrol

import (
	"os"
	"path/filepath"
	"testing"
)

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
	got, err := bhceCgroupMemoryAvailable(dir, membership)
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
	got, err := bhceCgroupMemoryAvailable(filepath.Dir(dir), membership)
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
	got, err := bhceCgroupMemoryAvailable(root, membership)
	if err != nil || got != 536870912 {
		t.Fatalf("nested available=%d error=%v", got, err)
	}
	if err := os.WriteFile(membership, []byte("0::/../../escape\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := bhceCgroupMemoryAvailable(root, membership); err == nil {
		t.Fatal("traversal accepted")
	}
}
