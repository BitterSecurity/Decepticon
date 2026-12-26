package cmd

import (
	"context"
	"fmt"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/health"
)

// addDeepRuntimeChecks runs read-only host diagnostics against the running
// Quantum runtime and sibling published services. Missing stack is not an
// error here: the base checks already report service status.
func addDeepRuntimeChecks(ctx context.Context, report *doctorReport) {
	addDeepRuntimeChecksForEngagement(ctx, report, "")
}

func addDeepRuntimeChecksForEngagement(ctx context.Context, report *doctorReport, engagement string) {
	env, err := config.LoadEnv(config.EnvPath())
	if err != nil {
		report.Checks = append(report.Checks, doctorCheck{
			Name: "runtime_deep", Required: false, OK: false,
			Detail:   fmt.Sprintf("runtime diagnostics skipped: %v", err),
			Recovery: "Run `decepticon onboard` and retry `decepticon doctor --deep`",
		})
		return
	}
	probeCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()

	start := len(report.Checks)
	runtime := health.DiagnoseQuantumAndKG(probeCtx, env)
	report.Checks = append(report.Checks, doctorCheck{
		Name: "runtime_quantum", Required: false, OK: runtime.Quantum.OK,
		Detail: runtime.Quantum.Detail, Recovery: recoveryHintFor("quantum"),
	})
	report.Checks = append(report.Checks, doctorCheck{
		Name: "runtime_kg", Required: false, OK: runtime.KG.OK,
		Detail: runtime.KG.Detail, Recovery: recoveryHintFor("kg"),
	})
	skillogy := health.ProbeSkillogy(probeCtx, env)
	report.Checks = append(report.Checks, doctorCheck{
		Name: "runtime_skillogy", Required: false, OK: skillogy.OK,
		Detail: skillogy.Detail, Recovery: recoveryHintFor("skillogy"),
	})
	if sandbox, probed := health.ProbeHostSandbox(probeCtx, env); probed {
		report.Checks = append(report.Checks, doctorCheck{
			Name: "runtime_sandbox", Required: false, OK: sandbox.OK,
			Detail: sandbox.Detail, Recovery: recoveryHintFor("sandbox"),
		})
	}
	if engagement != "" {
		report.Checks = append(report.Checks, doctorCheck{
			Name: "runtime_engagement", Required: false, OK: true,
			Detail: fmt.Sprintf("engagement %s accepted; scoped KG revision and node counts are unavailable until the Quantum diagnostics port", engagement),
		})
	}
	for i := start; i < len(report.Checks); i++ {
		if report.Checks[i].OK {
			report.Checks[i].Recovery = ""
		}
	}
}

func recoveryHintFor(name string) string {
	switch name {
	case "quantum":
		return "Start the stack with `decepticon start --no-update` and inspect `decepticon logs langgraph`"
	case "kg":
		return "Set NEO4J_PASSWORD in .env and verify Neo4j with `decepticon start --no-update`"
	case "skillogy":
		return "Check the skillogy service (`decepticon logs skillogy`); with DECEPTICON_USE_SKILLOGY off the filesystem fallback is active"
	case "sandbox":
		return "Check the host SANDBOX_URL healthz endpoint; no sandbox command is executed by this probe"
	default:
		return ""
	}
}
