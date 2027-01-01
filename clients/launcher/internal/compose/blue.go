package compose

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/ui"
)

// Never discover engine instructions in a client-writable workspace.
func (c *Compose) blueArgs(action string, files []string) ([]string, error) {
	if len(files) == 0 {
		return nil, fmt.Errorf("pass --file with the absolute path to a trusted AutoBot Compose file")
	}
	args := append([]string{}, c.Runtime.ComposeArgs...)
	args = append(args, "-p", infracontrol.ComposeProjectName()+"-blue")
	for _, file := range files {
		if !filepath.IsAbs(file) {
			return nil, fmt.Errorf("AutoBot Compose paths must be absolute")
		}
		info, err := os.Stat(file)
		if err != nil {
			return nil, err
		}
		if !info.Mode().IsRegular() {
			return nil, fmt.Errorf("expected a regular AutoBot Compose file")
		}
		args = append(args, "-f", file)
	}
	switch action {
	case "start":
		return append(args, "up", "-d", "--build", "--wait", "--wait-timeout", "600"), nil
	case "status":
		return append(args, "ps"), nil
	case "stop":
		return append(args, "stop"), nil
	default:
		return nil, fmt.Errorf("expected start, status or stop")
	}
}

// Blue controls a separate operator-provided AutoBot project on the host.
// Do not load the core stack's overrides or credentials into this project.
func (c *Compose) Blue(ctx context.Context, action string, files []string) error {
	args, err := c.blueArgs(action, files)
	if err != nil {
		return err
	}
	cmd := exec.CommandContext(ctx, c.Runtime.Bin, args...)
	cmd.Dir = filepath.Dir(files[0])
	for _, entry := range c.Runtime.Apply(os.Environ()) {
		if !strings.HasPrefix(strings.ToUpper(entry), "COMPOSE_") {
			cmd.Env = append(cmd.Env, entry)
		}
	}
	if os.Getenv("DECEPTICON_CORE_NETWORK") == "" {
		cmd.Env = append(cmd.Env, "DECEPTICON_CORE_NETWORK="+infracontrol.ComposeProjectName()+"_decepticon-net")
	}
	cmd.Stdout = ui.NeutralWriter{Writer: os.Stdout}
	cmd.Stderr = ui.NeutralWriter{Writer: os.Stderr}
	return cmd.Run()
}
