package cmd

import (
	"bytes"
	"os"
	"os/exec"
	"testing"
)

func TestJSONDiagnosticUsageError(t *testing.T) {
	if command := os.Getenv("TEST_JSON_DIAGNOSTIC_COMMAND"); command != "" {
		rootCmd.SetArgs([]string{command, "--json", "unexpected"})
		Execute()
		return
	}
	for _, name := range []string{"status", "doctor"} {
		t.Run(name, func(t *testing.T) {
			child := exec.Command(os.Args[0], "-test.run=^TestJSONDiagnosticUsageError$")
			child.Env = append(os.Environ(), "TEST_JSON_DIAGNOSTIC_COMMAND="+name, "DECEPTICON_HOME="+t.TempDir())
			var stdout, stderr bytes.Buffer
			child.Stdout, child.Stderr = &stdout, &stderr
			err := child.Run()
			if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != 1 || stdout.Len() != 0 || !bytes.Contains(stderr.Bytes(), []byte("unexpected")) {
				t.Fatalf("error=%v stdout=%q stderr=%q", err, stdout.String(), stderr.String())
			}
		})
	}
}
