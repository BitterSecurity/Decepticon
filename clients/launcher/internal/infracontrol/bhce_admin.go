package infracontrol

import (
	"context"
	"fmt"
	"os/exec"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

const legacyBHCEAdminPassword = "DecepticonBhceLocal2026!"

func (b *DockerComposeBackend) prepareBHCEAdminForActivation(ctx context.Context) (string, error) {
	env, err := config.LoadEnv(b.EnvFile)
	if err != nil {
		return "", fmt.Errorf("read BHCE configuration: %w", err)
	}
	current := strings.TrimSpace(env["BHCE_DEFAULT_ADMIN_PASSWORD"])
	if current != "" && current != legacyBHCEAdminPassword {
		return current, nil
	}
	probe := b.probeBHCEInstallation
	if probe == nil {
		probe = b.hasBHCEInstallation
	}
	installed, err := probe(ctx)
	if err != nil {
		return "", fmt.Errorf("cannot verify BHCE admin installation; refusing ad activation: %w", err)
	}
	if installed {
		return "", fmt.Errorf("BHCE admin uses the published legacy password; refusing ad activation. Stop existing ad services and reset the admin account through a verified recovery procedure. Changing .env alone does not rotate an existing account")
	}
	secrets, err := config.NewInstallationSecrets()
	if err != nil {
		return "", fmt.Errorf("generate BHCE admin credential: %w", err)
	}
	if err := config.SetEnvKey(b.EnvFile, "BHCE_DEFAULT_ADMIN_PASSWORD", secrets.BhceDefaultAdminPassword); err != nil {
		return "", fmt.Errorf("persist BHCE admin credential: %w", err)
	}
	return secrets.BhceDefaultAdminPassword, nil
}

func (b *DockerComposeBackend) hasBHCEInstallation(ctx context.Context) (bool, error) {
	env, err := config.LoadEnv(b.EnvFile)
	if err != nil {
		return false, err
	}
	db := config.Get(env, "BHCE_POSTGRES_DB", "bloodhound")
	query := func(database, sql string, vars ...string) (bool, error) {
		args := append(b.baseArgs(), "exec", "-T", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1", "--username", "decepticon", "--dbname", database, "-t", "-A")
		args = append(args, vars...)
		runner := b.runBHCEQuery
		if runner == nil {
			runner = runBHCEComposeQuery
		}
		out, err := runner(ctx, args, sql+"\n")
		if err != nil {
			return false, fmt.Errorf("query BHCE installation state: %w", err)
		}
		switch strings.TrimSpace(string(out)) {
		case "t":
			return true, nil
		case "f":
			return false, nil
		default:
			return false, fmt.Errorf("unexpected BHCE installation state response")
		}
	}
	exists, err := query("litellm", "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = :'bhce_db')", "-v", "bhce_db="+db)
	if err != nil || !exists {
		return false, err
	}
	exists, err = query(db, "SELECT to_regclass('public.installations') IS NOT NULL")
	if err != nil || !exists {
		return false, err
	}
	return query(db, "SELECT EXISTS (SELECT 1 FROM public.installations)")
}

func runBHCEComposeQuery(ctx context.Context, args []string, sql string) ([]byte, error) {
	cmd := exec.CommandContext(ctx, "docker", args...)
	cmd.Env = ComposeCommandEnv()
	cmd.Stdin = strings.NewReader(sql)
	return cmd.CombinedOutput()
}
