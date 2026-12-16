package infracontrol

import (
	"os"
	"path/filepath"
	"testing"
)

func TestBHCECgroupMemoryAvailable(t *testing.T) {
	dir := t.TempDir()
	for name, value := range map[string]string{"memory.max": "2147483648\n", "memory.current": "1610612736\n"} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(value), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	got, err := bhceCgroupMemoryAvailable(dir)
	if err != nil || got != 536870912 {
		t.Fatalf("available=%d error=%v", got, err)
	}
}
