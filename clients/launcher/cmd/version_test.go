package cmd

import (
	"bytes"
	"os"
	"strings"
	"testing"
)

// executedOutput runs one root invocation with a captured stdout and restores
// the package globals it touched.
func executedOutput(t *testing.T, args ...string) string {
	t.Helper()
	var buf bytes.Buffer
	rootCmd.SetOut(&buf)
	t.Cleanup(func() { rootCmd.SetOut(os.Stdout) })
	rootCmd.SetArgs(args)
	t.Cleanup(func() { rootCmd.SetArgs(nil) })
	prepareRoot()
	if _, err := rootCmd.ExecuteC(); err != nil {
		t.Fatalf("execute %v: %v", args, err)
	}
	return buf.String()
}

func TestVersionCommandMatchesVersionFlag(t *testing.T) {
	old := version
	t.Cleanup(func() { version = old })
	version = "v9.9.9-test"

	// Given the word `version` as the first argument instead of the flag.
	found, rest, err := rootCmd.Find([]string{"version"})
	if err != nil || found != versionCmd {
		name := "<nil>"
		if found != nil {
			name = found.Name()
		}
		t.Fatalf("dispatch: got %q (rest %v, err %v)", name, rest, err)
	}

	// When the subcommand and the flag each print the version.
	subcommand := executedOutput(t, "version")
	flag := executedOutput(t, "--version")

	// Then both report the version identically, so they cannot drift.
	if subcommand != flag {
		t.Fatalf("subcommand %q != flag %q", subcommand, flag)
	}
	if want := "Decepticon v9.9.9-test\n"; subcommand != want {
		t.Fatalf("version output %q, want %q", subcommand, want)
	}
}

func TestSourceVersionDisplayUsesDevelopmentBase(t *testing.T) {
	previous := version
	t.Cleanup(func() { version = previous })
	version = "dev"
	if !strings.HasSuffix(devVersion, "-dev") {
		t.Fatalf("development display version %q drifted", devVersion)
	}
	if got, want := versionLine(), "Decepticon "+devVersion+"\n"; got != want {
		t.Fatalf("version output %q, want %q", got, want)
	}
}

func TestVersionCommandRejectsExtraArguments(t *testing.T) {
	if err := versionCmd.Args(versionCmd, []string{"extra"}); err == nil {
		t.Fatal("extra argument accepted")
	}
}

func TestVersionCommandIsListedInRootHelp(t *testing.T) {
	old := version
	t.Cleanup(func() { version = old })
	version = "v9.9.9-test"

	help := executedOutput(t, "--help")
	if !strings.Contains(help, "decepticon version") {
		t.Fatal("version missing from root help")
	}
}
