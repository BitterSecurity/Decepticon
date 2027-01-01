package cmd

import "testing"

func TestColimaHomeSocketWouldBlockStart(t *testing.T) {
	blocked := colimaHomeSocketUnmountable(
		"darwin",
		"unix:///Users/op/.colima/default/docker.sock",
		"/Users/op/.decepticon/run/ops.sock",
		"/Users/op",
	)
	if !blocked {
		t.Fatal("Colima virtiofs home socket must be treated as unmountable so start can skip the overlay")
	}
}

func TestColimaAllowsSocketOutsideHomeShare(t *testing.T) {
	if colimaHomeSocketUnmountable(
		"darwin",
		"unix:///Users/op/.colima/default/docker.sock",
		"/Users/Shared/decepticon-run/ops.sock",
		"/Users/op",
	) {
		t.Fatal("a socket outside the home share must still be bind-mounted")
	}
}

func TestLinuxDockerNeverSkipsOpsSocketMount(t *testing.T) {
	if colimaHomeSocketUnmountable(
		"linux",
		"unix:///var/run/docker.sock",
		"/home/op/.decepticon/run/ops.sock",
		"/home/op",
	) {
		t.Fatal("Linux Docker must keep the opscontrol bind mount")
	}
}
