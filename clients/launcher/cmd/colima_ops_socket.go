package cmd

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

func dockerEngineHost() string {
	if host := strings.TrimSpace(os.Getenv("DOCKER_HOST")); host != "" {
		return host
	}
	out, err := exec.Command("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}").Output()
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

// colimaHomeSocketUnmountable reports whether Compose would try to bind a
// Unix socket that lives on Colima's virtiofs home share. That bind fails
// with "operation not supported" and blocks langgraph from starting.
func colimaHomeSocketUnmountable(goos, dockerHost, socketPath, userHome string) bool {
	if goos != "darwin" || userHome == "" || socketPath == "" {
		return false
	}
	if !strings.Contains(dockerHost, "/.colima/") {
		return false
	}
	home := filepath.Clean(userHome)
	sock := filepath.Clean(socketPath)
	return sock == home || strings.HasPrefix(sock, home+string(os.PathSeparator))
}

func colimaOpsSocketError(goos, dockerHost, socketPath, userHome string) error {
	if !colimaHomeSocketUnmountable(goos, dockerHost, socketPath, userHome) {
		return nil
	}
	return fmt.Errorf("opscontrol_socket_unmountable: Colima cannot bind-mount the opscontrol Unix socket at %s because that path is on the virtiofs home share. langgraph needs this socket at /var/run/decepticon-ops.sock for ops tools. Set DECEPTICON_OPSCONTROL_RUN_DIR to a directory the Colima VM can see and forward that socket into the VM, or use Docker Desktop. Start stopped so the stack does not come up without a reachable ops socket. Do not expose the control socket over TCP", socketPath)
}

func localProbeImage() string {
	out, err := exec.Command("docker", "images", "-q").Output()
	if err != nil {
		return ""
	}
	for _, id := range strings.Split(string(out), "\n") {
		if id = strings.TrimSpace(id); id != "" {
			return id
		}
	}
	return ""
}

func bindProbeSupported(goos string) bool {
	return goos != "windows"
}

// probeOpsSocketBind asks the Docker engine to bind-mount the host socket
// the same way the langgraph overlay will. A virtiofs share that cannot
// materialize the socket fails here instead of later as a raw Compose error.
// The probe uses a local image only: start must not pull alpine:3.20.
func probeOpsSocketBind(socketPath string) error {
	if !bindProbeSupported(runtime.GOOS) {
		return nil
	}
	image := localProbeImage()
	if image == "" {
		return nil
	}
	name := fmt.Sprintf("decepticon-ops-sock-probe-%d", os.Getpid())
	if rmOut, rmErr := exec.Command("docker", "rm", "-f", name).CombinedOutput(); rmErr != nil && !strings.Contains(string(rmOut), "No such container") {
		return fmt.Errorf("remove leftover ops socket probe container: %s", strings.TrimSpace(string(rmOut)))
	}
	out, err := exec.Command(
		"docker", "create", "--pull", "never", "--name", name,
		"-v", socketPath+":/var/run/decepticon-ops.sock",
		image,
	).CombinedOutput()
	rmOut, rmErr := exec.Command("docker", "rm", "-f", name).CombinedOutput()
	if err != nil {
		return fmt.Errorf("opscontrol_socket_unmountable: Docker cannot bind-mount the opscontrol Unix socket at %s into langgraph (%s). langgraph needs this socket at /var/run/decepticon-ops.sock for ops tools. Set DECEPTICON_OPSCONTROL_RUN_DIR to a directory the container VM can see and forward that socket into the VM. Start stopped so the stack does not come up without a reachable ops socket. Do not expose the control socket over TCP", socketPath, strings.TrimSpace(string(out)))
	}
	if rmErr != nil && !strings.Contains(string(rmOut), "No such container") {
		return fmt.Errorf("remove ops socket probe container: %s", strings.TrimSpace(string(rmOut)))
	}
	return nil
}

func requireBindableOpsSocket(socketPath string) error {
	userHome, err := os.UserHomeDir()
	if err != nil {
		userHome = ""
	}
	if err := colimaOpsSocketError(runtime.GOOS, dockerEngineHost(), socketPath, userHome); err != nil {
		return err
	}
	return probeOpsSocketBind(socketPath)
}
