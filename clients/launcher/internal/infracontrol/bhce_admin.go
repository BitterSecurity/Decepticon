package infracontrol

import (
	"context"
	"fmt"
	"strconv"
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
	probe := b.probeBHCEInstallation
	if probe == nil {
		probe = b.hasBHCEInstallation
	}
	installed, err := probe(ctx)
	if err != nil {
		return "", fmt.Errorf("cannot verify BHCE admin installation; refusing ad activation: %w", err)
	}
	if installed {
		if current == "" || current == legacyBHCEAdminPassword {
			return "", fmt.Errorf("BHCE admin credential is absent or published; refusing ad activation. Changing .env alone does not rotate an existing account")
		}
		method, digest, err := b.bhceAdminDigest(ctx)
		if err != nil {
			return "", fmt.Errorf("cannot verify persisted BHCE admin; refusing ad activation: %w", err)
		}
		if err := verifyBHCEAdminDigest(method, digest, current); err != nil {
			return "", err
		}
		return current, nil
	}
	if current != "" && current != legacyBHCEAdminPassword {
		return current, nil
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
			runner = b.runBHCEComposeQuery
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
	installationsExist, err := query(db, "SELECT to_regclass('public.installations') IS NOT NULL")
	if err != nil {
		return false, err
	}
	if installationsExist {
		installed, err := query(db, "SELECT EXISTS (SELECT 1 FROM public.installations)")
		if err != nil || installed {
			return installed, err
		}
	}
	usersExist, err := query(db, "SELECT to_regclass('public.users') IS NOT NULL")
	if err != nil || !usersExist {
		return false, err
	}
	return query(db, "SELECT EXISTS (SELECT 1 FROM public.users)")
}

func (b *DockerComposeBackend) runBHCEComposeQuery(ctx context.Context, args []string, sql string) ([]byte, error) {
	cmd, err := b.command(ctx, args...)
	if err != nil {
		return nil, err
	}
	cmd.Stdin = strings.NewReader(sql)
	return cmd.CombinedOutput()
}

func (b *DockerComposeBackend) bhceAdminDigest(ctx context.Context) (string, string, error) {
	env, err := config.LoadEnv(b.EnvFile)
	if err != nil {
		return "", "", err
	}
	db := config.Get(env, "BHCE_POSTGRES_DB", "bloodhound")
	principal := config.Get(env, "BHCE_DEFAULT_ADMIN_USERNAME", "admin")
	args := append(b.baseArgs(), "exec", "-T", "postgres", "psql", "-X", "-v", "ON_ERROR_STOP=1", "--username", "decepticon", "--dbname", db, "-t", "-A")
	args = append(args, "-v", "admin_principal="+principal)
	runner := b.runBHCEQuery
	if runner == nil {
		runner = b.runBHCEComposeQuery
	}
	out, err := runner(ctx, args, "SELECT LEFT(s.digest_method, 32) || '|' || LEFT(s.digest, 512) FROM public.auth_secrets s JOIN public.users u ON u.id = s.user_id WHERE u.principal_name = :'admin_principal' LIMIT 2;\n")
	if err != nil {
		return "", "", err
	}
	if len(out) > 1024 {
		return "", "", fmt.Errorf("BHCE admin digest response is too large")
	}
	lines := strings.Split(strings.TrimSpace(string(out)), "\n")
	if len(lines) != 1 {
		return "", "", fmt.Errorf("expected one BHCE admin account")
	}
	parts := strings.SplitN(lines[0], "|", 2)
	if len(parts) != 2 || parts[0] == "" || parts[1] == "" {
		return "", "", fmt.Errorf("missing BHCE admin digest")
	}
	return parts[0], parts[1], nil
}

func (b *DockerComposeBackend) rejectPersistedBHCERecreate(ctx context.Context) error {
	args := append(b.baseArgs(), "ps", "-aq", "bhce")
	psCmd, err := b.command(ctx, args...)
	if err != nil {
		return err
	}
	out, err := psCmd.Output()
	if err != nil {
		return fmt.Errorf("cannot inspect existing BHCE container; refusing ad activation: %w", err)
	}
	ids := strings.Fields(string(out))
	if len(ids) > 1 {
		return fmt.Errorf("ambiguous BHCE containers; refusing ad activation")
	}
	if len(ids) == 0 {
		return nil
	}
	// Keep inspection output in memory. Never include container env in an error.
	inspectCmd, err := b.engineCommand(ctx, "inspect", "--format", `{{range .Config.Env}}{{printf "%q\n" .}}{{end}}`, ids[0])
	if err != nil {
		return err
	}
	out, err = inspectCmd.Output()
	if err != nil {
		return fmt.Errorf("cannot inspect BHCE reset state; refusing ad activation: %w", err)
	}
	if len(out) > 65536 {
		return fmt.Errorf("BHCE container environment is too large; refusing ad activation")
	}
	var entries []string
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		entry, err := strconv.Unquote(line)
		if err != nil {
			return fmt.Errorf("ambiguous BHCE reset state; refusing ad activation")
		}
		entries = append(entries, entry)
	}
	if bhceRecreateEnabled(entries) {
		return fmt.Errorf("existing BHCE container has one-time admin recreation enabled; refusing ad activation")
	}
	return nil
}

func bhceRecreateEnabled(entries []string) bool {
	for _, entry := range entries {
		key, value, ok := strings.Cut(entry, "=")
		if strings.EqualFold(key, "bhe_recreate_default_admin") && (!ok || !strings.EqualFold(strings.TrimSpace(value), "false")) {
			return true
		}
	}
	return false
}
