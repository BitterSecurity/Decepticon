package cmd

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/health"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/infracontrol"
	containerruntime "github.com/BitterSecurity/Decepticon/clients/launcher/internal/runtime"
	"github.com/spf13/cobra"
)

var errDoctorFailed = errors.New("required checks failed; see recovery commands in the doctor report")

type doctorCheck struct {
	Name     string `json:"name"`
	Required bool   `json:"required"`
	OK       bool   `json:"ok"`
	Detail   string `json:"detail"`
	Recovery string `json:"recovery,omitempty"`
}

type doctorReport struct {
	OK     bool          `json:"ok"`
	Checks []doctorCheck `json:"checks"`
}

func init() {
	command := &cobra.Command{
		Use:   "doctor",
		Short: "Read-only installation and service diagnostics",
		Long: `Run read-only diagnostics on the Decepticon installation.

It checks (in order): the selected container runtime and Compose,
configuration (.env and docker-compose.yml) and
authentication, LangGraph readiness, the opscontrol Unix socket and
daemon health, and optional blue-team monitoring endpoints.

With --deep, read-only runtime diagnostics also run inside the
langgraph container (python -m decepticon.diagnostics): KG store
reachability, Skillogy health, HITL/model-fallback slot resolution and
the MCP auth mode.

Nothing is modified. The command exits non-zero when a required check
fails; optional checks are reported but do not affect the exit code.`,
		Example: `  decepticon doctor           Run all diagnostics and print a report
  decepticon doctor --json    Print a machine-readable report for CI
  decepticon doctor --share   Preview a report suitable for sharing
  decepticon doctor --deep    Also run the in-container runtime diagnostics`,
		Args: cobra.NoArgs,
	}
	command.Flags().Bool("json", false, "Print a machine-readable report")
	command.Flags().Bool("share", false, "Preview a redacted support report; do not save or upload it")
	command.Flags().Bool("deep", false, "Also run read-only runtime diagnostics inside the langgraph container (requires the stack)")
	command.Flags().String("engagement", "", "Scope deep KG revision and node counts to this engagement")
	command.RunE = func(cmd *cobra.Command, _ []string) error {
		engagement, _ := cmd.Flags().GetString("engagement")
		share, _ := cmd.Flags().GetBool("share")
		deep, _ := cmd.Flags().GetBool("deep")
		if share && (deep || engagement != "") {
			return fmt.Errorf("--share cannot be combined with --deep or --engagement")
		}
		if engagement != "" {
			valid, _ := regexp.MatchString(`^[a-z0-9][a-z0-9-]{1,62}[a-z0-9]$`, engagement)
			if !valid {
				return fmt.Errorf("invalid engagement slug")
			}
			if !deep {
				return fmt.Errorf("--engagement requires --deep")
			}
		}
		report, rt := diagnose(cmd.Context())
		if deep {
			addDeepRuntimeChecksForEngagement(cmd.Context(), &report, engagement)
		}
		jsonOutput, err := cmd.Flags().GetBool("json")
		if err != nil {
			return err
		}
		if share {
			if err := printDoctorShare(cmd, report, rt, jsonOutput); err != nil {
				return err
			}
		} else if jsonOutput {
			if err := json.NewEncoder(cmd.OutOrStdout()).Encode(report); err != nil {
				return fmt.Errorf("write doctor report: %w", err)
			}
		} else {
			for _, check := range report.Checks {
				status := "ok"
				if !check.OK {
					status = "failed"
					if !check.Required {
						status = "optional"
					}
				}
				cmd.Printf("%s: %s — %s\n", check.Name, status, check.Detail)
				if check.Recovery != "" {
					cmd.Printf("  Recovery: %s\n", check.Recovery)
				}
			}
		}
		if !report.OK {
			return errDoctorFailed
		}
		return nil
	}
	rootCmd.AddCommand(command)
}

func diagnose(ctx context.Context) (doctorReport, containerruntime.Runtime) {
	report := doctorReport{OK: true}
	add := func(name string, required, ok bool, detail, recovery string) {
		if ok {
			recovery = ""
		}
		report.Checks = append(report.Checks, doctorCheck{name, required, ok, detail, recovery})
		if required && !ok {
			report.OK = false
		}
	}
	detectCtx, cancelDetect := context.WithTimeout(ctx, 3*time.Second)
	rt, runtimeErr := containerruntime.DetectContext(detectCtx)
	cancelDetect()
	runtimeDetail := "selected container runtime"
	if runtimeErr != nil {
		runtimeDetail = runtimeErr.Error()
	} else {
		runtimeDetail = rt.Name + " container runtime responds"
	}
	add("runtime", true, runtimeErr == nil, runtimeDetail, "Install or start Docker, Podman, or nerdctl; retry `decepticon doctor`")
	composeOK := false
	if runtimeErr == nil {
		composeOK = doctorExec(ctx, rt, append(append([]string{}, rt.ComposeArgs...), "version")...) == nil
	}
	add("compose", true, composeOK, "Selected runtime Compose response (3s timeout)", "Install or enable Compose for the selected container runtime")
	env, configErr := config.LoadEnv(config.EnvPath())
	_, composeErr := os.Stat(filepath.Join(config.DecepticonHome(), "docker-compose.yml"))
	add("config", true, configErr == nil && composeErr == nil, "Readable configuration and Compose file presence", "Run `decepticon onboard` for a new install; for existing installs inspect `decepticon status` before changing configuration")
	authOK := configErr == nil && config.ValidateAuth(env) == nil
	add("auth", true, authOK, "Configured authentication method (presence only; provider login validity is not tested)", "Run `decepticon onboard` to configure an authentication method")
	client := &http.Client{Timeout: 3 * time.Second, CheckRedirect: func(_ *http.Request, _ []*http.Request) error { return http.ErrUseLastResponse }}
	graphCtx, cancelGraph := context.WithTimeout(ctx, 3*time.Second)
	graphErr := health.ProbeLangGraph(graphCtx, env)
	cancelGraph()
	graphDetail := "Host LangGraph HTTP and decepticon assistant ready"
	if graphErr != nil {
		graphDetail = graphErr.Error()
	}
	add("langgraph", true, graphErr == nil, graphDetail, "Inspect LANGGRAPH_PORT and published ports; compare host connectivity with container health using `decepticon logs langgraph`; retry `decepticon start --no-update`")
	socket := infracontrol.HostSocketPath()
	info, socketErr := os.Stat(socket)
	add("opscontrol_socket", false, socketErr == nil && info.Mode()&os.ModeSocket != 0, "Opscontrol Unix socket presence", "Run `decepticon infracontrol status`; start with `decepticon start --no-update`")
	transport := &http.Transport{DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{Timeout: 3 * time.Second}).DialContext(ctx, "unix", socket)
	}}
	defer transport.CloseIdleConnections()
	opsClient := &http.Client{Transport: transport, Timeout: 3 * time.Second}
	add("opscontrol", false, doctorHTTP(ctx, opsClient, "http://opscontrol/v1/health"), "Opscontrol daemon health response", "Run `decepticon infracontrol status`; inspect `decepticon logs`")
	for _, component := range []struct{ name, key, fallback string }{{"blue_sensor", "BLUE_SENSOR_URL", "http://127.0.0.1:18081"}, {"blue_monitor", "BLUE_MONITOR_URL", "http://127.0.0.1:18085"}} {
		endpoint := config.Get(env, component.key, component.fallback)
		detail := "No host endpoint configured; monitoring status unknown"
		ok := false
		if endpoint != "" {
			ok = doctorHTTP(ctx, client, endpoint+"/metrics")
			detail = "Configured host endpoint health response"
		}
		add(component.name, false, ok, detail, "Run `decepticon logs`; configure a host-reachable "+component.key+" and retry `decepticon doctor`")
	}
	return report, rt
}

func doctorExec(ctx context.Context, rt containerruntime.Runtime, args ...string) error {
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, rt.Bin, args...)
	command.Env = rt.Apply(os.Environ())
	command.WaitDelay = time.Second
	return command.Run()
}

func doctorHTTP(ctx context.Context, client *http.Client, endpoint string) bool {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return false
	}
	response, err := client.Do(request)
	if err != nil {
		return false
	}
	defer response.Body.Close()
	return response.StatusCode >= 200 && response.StatusCode < 300
}
