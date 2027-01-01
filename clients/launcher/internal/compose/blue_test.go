package compose

import (
	"os"
	"path/filepath"
	"reflect"
	"testing"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
)

func TestBlueRequiresExplicitHostFiles(t *testing.T) {
	f := filepath.Join(t.TempDir(), "trusted file.yaml")
	if err := os.WriteFile(f, []byte("services: {}"), 0600); err != nil {
		t.Fatal(err)
	}
	t.Setenv(infracontrol.ComposeProjectEnv, "isolated")
	for _, prefix := range [][]string{{"compose"}, nil} {
		c := Compose{Runtime: runtime.Runtime{ComposeArgs: prefix}}
		for _, bad := range [][]string{nil, {"relative"}, {filepath.Dir(f)}, {f + "-missing"}} {
			if _, err := c.blueArgs("start", bad); err == nil {
				t.Fatalf("accepted %q", bad)
			}
		}
		if _, err := c.blueArgs("down", []string{f}); err == nil {
			t.Fatal("accepted arbitrary action")
		}
		for action, tail := range map[string][]string{"start": {"up", "-d", "--build", "--wait", "--wait-timeout", "600"}, "status": {"ps"}, "stop": {"stop"}} {
			args, err := c.blueArgs(action, []string{f})
			want := append(append([]string{}, prefix...), "-p", "isolated-blue", "-f", f)
			if err != nil || !reflect.DeepEqual(args, append(want, tail...)) {
				t.Fatalf("%v: %v", args, err)
			}
		}
	}
}
