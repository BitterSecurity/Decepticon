package cmd

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/spf13/cobra"
)

func TestDoctorShareNeverPrintsDetailedProbeInputs(t *testing.T) {
	const private = "private-host.example/secret-path?token=secret"
	raw := doctorReport{Checks: []doctorCheck{
		{Name: "langgraph", Required: true, Detail: private, Recovery: private},
		{Name: private, OK: true, Detail: private},
		{Name: "auth", Required: true, OK: true, Detail: private},
	}}
	for _, test := range []struct {
		name   string
		asJSON bool
	}{{"preview", false}, {"json", true}} {
		t.Run(test.name, func(t *testing.T) {
			cmd := &cobra.Command{}
			cmd.SetContext(context.Background())
			var out bytes.Buffer
			cmd.SetOut(&out)
			if err := printDoctorShare(cmd, raw, containerruntime.Runtime{Name: "docker", Version: private}, test.asJSON); err != nil {
				t.Fatal(err)
			}
			if strings.Contains(out.String(), private) || strings.Contains(out.String(), "token=") {
				t.Fatalf("private probe information in share output: %s", &out)
			}
			if test.asJSON {
				var decoded doctorShareReport
				if err := json.Unmarshal(out.Bytes(), &decoded); err != nil {
					t.Fatal(err)
				}
				if len(decoded.Checks) != 2 || decoded.Checks[0].OK || decoded.RuntimeVersion != "unknown" ||
					decoded.ModelConfiguration != "present" || decoded.ProviderResponse != "not_tested" {
					t.Fatalf("unexpected support report: %+v", decoded)
				}
			} else if !strings.Contains(out.String(), "langgraph: failed (required)") || !strings.Contains(out.String(), "provider response: not_tested") {
				t.Fatalf("failure or provider status missing: %s", &out)
			}
		})
	}
}

func TestDoctorShareRejectsEngagementDetailsBeforeProbing(t *testing.T) {
	cmd, _, err := rootCmd.Find([]string{"doctor"})
	if err != nil {
		t.Fatal(err)
	}
	flags := cmd.Flags()
	for name, value := range map[string]string{"share": "true", "deep": "true"} {
		flag := flags.Lookup(name)
		original, changed := flag.Value.String(), flag.Changed
		t.Cleanup(func() {
			if err := flag.Value.Set(original); err != nil {
				t.Error(err)
			}
			flag.Changed = changed
		})
		if err := flags.Set(name, value); err != nil {
			t.Fatal(err)
		}
	}
	if err := cmd.RunE(cmd, nil); err == nil || !strings.Contains(err.Error(), "--share cannot be combined") {
		t.Fatalf("expected conflicting diagnostic flags to fail, got %v", err)
	}
}

func TestDoctorShareInspectsOnlyTheSelectedStack(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("inspect fixture uses a Unix shell")
	}
	t.Setenv("DECEPTICON_STACK_NAME", "share-fixture")
	t.Setenv("DECEPTICON_COMPOSE_PROJECT", "support-fixture")
	bin := filepath.Join(t.TempDir(), "fake-engine")
	if err := os.WriteFile(bin, []byte(`#!/bin/sh
[ "$1" = inspect ] && [ "$6" = decepticon-share-fixture-langgraph ] || exit 2
printf '%s\n' "$DOCTOR_SHARE_FIXTURE"
`), 0o700); err != nil {
		t.Fatal(err)
	}
	rt := containerruntime.Runtime{Name: "docker", EngineBin: bin}
	const imageID = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	t.Setenv("DOCTOR_SHARE_FIXTURE", `{"project":"support-fixture","image":"`+imageID+`","memory":2147483648,"state":{"Status":"exited","OOMKilled":true,"ExitCode":137,"Health":{"Status":"unhealthy","Log":[{"Output":"private token"}]}}}`)
	got := inspectDoctorShareService(context.Background(), rt, "langgraph")
	if got.State != "exited" || got.Health != "unhealthy" || got.ImageID != "sha256:"+imageID ||
		got.OOMKilled == nil || !*got.OOMKilled || got.ExitCode == nil || *got.ExitCode != 137 ||
		got.MemoryLimitBytes == nil || *got.MemoryLimitBytes != 2147483648 {
		t.Fatalf("lost container observations: %+v", got)
	}
	t.Setenv("DOCTOR_SHARE_FIXTURE", `{"project":"other-project","image":"`+imageID+`","memory":1,"state":{"Status":"running","OOMKilled":false}}`)
	got = inspectDoctorShareService(context.Background(), rt, "langgraph")
	if got.State != "unknown" || got.Health != "unknown" || got.ImageID != "" || got.OOMKilled != nil || got.MemoryLimitBytes != nil {
		t.Fatalf("misattributed another project's container: %+v", got)
	}
}
