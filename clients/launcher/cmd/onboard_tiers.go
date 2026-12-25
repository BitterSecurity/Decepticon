package cmd

import (
	"fmt"
	"slices"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

type tierStatus int

const (
	missingTier tierStatus = iota
	uncertainTier
	coveredTier
)

func methodCoverageStatus(method string, env map[string]string, usable []string) ([]string, tierStatus) {
	if slices.Contains(usable, method) {
		tiers := config.MethodTiers(method, env)
		if len(tiers) == 0 {
			return nil, missingTier
		}
		return tiers, coveredTier
	}
	// A Vertex service account path may only exist inside the container.
	if method == methodVertexAPI && config.VertexHasLocalConfig(env) {
		return config.MethodTiers(method, env), uncertainTier
	}
	return nil, missingTier
}

func checkSingleModelCoverage(model string, env map[string]string, usable []string) onboardGateResult {
	provider, slug, _ := strings.Cut(model, "/")
	if !validDesktopModel(model) || config.IsPlaceholder(provider) || config.IsPlaceholder(slug) {
		return onboardGateResult{Problems: []string{"The selected model is invalid or a placeholder."}}
	}
	method, ok := config.MatchModelRoute(provider, slug)
	if !ok {
		return onboardGateResult{Warnings: []string{"Verify the selected model route and its credential in the runtime."}}
	}
	tiers, status := methodCoverageStatus(method, env, usable)
	if len(tiers) > 0 && status == coveredTier {
		return onboardGateResult{}
	}
	if status == uncertainTier {
		return onboardGateResult{Warnings: []string{"Verify the selected model route and its credential in the runtime."}}
	}
	return onboardGateResult{Problems: []string{"No matching credential for the selected model."}}
}

func collectTierCoverage(env map[string]string, selected, usable []string) map[string]tierStatus {
	raw := strings.TrimSpace(env["DECEPTICON_AUTH_PRIORITY"])
	priority := strings.Split(strings.ToLower(raw), ",")
	for i, name := range priority {
		priority[i] = strings.TrimSpace(name)
	}
	coverage := make(map[string]tierStatus)
	for _, method := range config.DefaultAuthPriority() {
		if selected != nil && !slices.Contains(selected, method) {
			continue
		}
		if raw != "" && !slices.Contains(priority, method) {
			continue
		}
		tiers, status := methodCoverageStatus(method, env, usable)
		for _, tier := range tiers {
			coverage[tier] = max(coverage[tier], status)
		}
	}
	return coverage
}

// checkOnboardProfile inspects only values persisted in env (ignoring transient
// host overrides) to verify that the selected profile's required tiers are covered.
func checkOnboardProfile(env map[string]string, selected, usable []string) onboardGateResult {
	for _, key := range []string{"DECEPTICON_FORCED_MODEL", "DECEPTICON_DESKTOP_MODEL"} {
		if model := strings.TrimSpace(env[key]); model != "" {
			return checkSingleModelCoverage(model, env, usable)
		}
	}
	profile := strings.TrimSpace(env["DECEPTICON_MODEL_PROFILE"])
	if profile == "" {
		profile = "eco"
	}
	required, ok := config.ProfileRequiredTiers(profile)
	if !ok {
		return onboardGateResult{Problems: []string{"Unknown DECEPTICON_MODEL_PROFILE. Choose eco, max or test."}}
	}
	coverage := collectTierCoverage(env, selected, usable)
	if len(coverage) == 0 {
		return onboardGateResult{Problems: []string{"No runtime credential recognized. Check the selected credentials and DECEPTICON_AUTH_PRIORITY."}}
	}
	var gate onboardGateResult
	for _, tier := range required {
		switch coverage[tier] {
		case missingTier:
			gate.Problems = append(gate.Problems, fmt.Sprintf(
				"Profile '%s' requires %s. Add a provider covering this tier or choose a compatible profile. No changes were saved.",
				profile, strings.ToUpper(tier)))
		case uncertainTier:
			gate.Warnings = append(gate.Warnings, fmt.Sprintf(
				"Cannot verify %s coverage locally. Check the runtime credentials.",
				strings.ToUpper(tier)))
		}
	}
	return gate
}
