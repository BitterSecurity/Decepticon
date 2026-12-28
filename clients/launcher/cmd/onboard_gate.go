package cmd

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"strings"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

// Onboarding completion gate.
//
// The wizard must not finish until at least one selected method is
// actually usable — a placeholder key, an OAuth toggle with no token
// or credential file behind it, or a local server with nothing
// loaded all used to sail through and die on the first LLM call.
// After each form pass, evaluateOnboardGate classifies the answers:
//
//   - Problems block completion and return the user to the form
//     (answers retained; Ctrl+C still cancels without writing .env).
//   - Warnings are shown once on success and do not block.
//
// Blocking policy:
//   - No selected method usable at all → problem, with the reason
//     for each selected method (config.ProviderProblem).
//   - A selected local provider (LM Studio / Ollama) that is
//     unreachable, has no (tool-capable) model loaded, or serves a
//     different model than entered → problem even when another
//     provider is usable. The user explicitly picked a local server
//     they control; leaving a known-broken entry in the priority
//     list just defers the failure to the first run, and the fix
//     (start server / load model) can be done without leaving the
//     wizard — the loop re-probes on the next pass. A sole loaded
//     LM Studio model is auto-selected instead of blocking.
//   - Custom OpenAI / Ollama Cloud endpoints are probed with the
//     entered key (GET /models): an auth rejection (401/403) is a
//     problem — the endpoint answered and refused the key.
//     Unreachability is only a warning: a custom endpoint may live
//     on a container network or VPN that the host cannot see but
//     the Decepticon containers can, so host-side silence does not
//     prove the configuration wrong. A reachable endpoint whose
//     model list lacks the entered model also only warns, since
//     gateways commonly serve aliases they do not list.
//   - Any other selected-but-unusable method (e.g. OAuth left blank
//     next to a working API key) warns: the minimum-one requirement
//     is met, and the user may intend to complete that login later;
//     the toggle stays in .env so doing so needs no re-onboard.

// endpointProbe is the outcome of probing an OpenAI-compatible
// endpoint's /models with the entered key.
type endpointProbe struct {
	Reachable bool
	Status    int      // HTTP status of the answering candidate, 0 if none answered
	Models    []string // model ids from a 200 response
	Err       error    // last transport error when nothing answered
}

// probeOpenAIEndpoint queries base's /models with a Bearer key,
// trying the same host candidates as local discovery
// (host.docker.internal → loopback fallback). Bounded by
// localModelDiscoveryTimeout across all candidates.
func probeOpenAIEndpoint(client *http.Client, base, key string) endpointProbe {
	ctx, cancel := context.WithTimeout(context.Background(), localModelDiscoveryTimeout)
	defer cancel()

	var probe endpointProbe
	for _, candidate := range candidateProbeURLs(strings.TrimSpace(base)) {
		endpoint := lmStudioModelsURL(candidate)
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
		if err != nil {
			probe.Err = err
			continue
		}
		if strings.TrimSpace(key) != "" {
			req.Header.Set("Authorization", "Bearer "+strings.TrimSpace(key))
		}
		resp, err := client.Do(req)
		if err != nil {
			probe.Err = err
			if ctx.Err() != nil {
				break
			}
			continue
		}
		body, _ := io.ReadAll(io.LimitReader(resp.Body, ollamaProbeMaxBody))
		resp.Body.Close()
		probe.Reachable = true
		probe.Status = resp.StatusCode
		probe.Err = nil
		if resp.StatusCode == http.StatusOK {
			if models, err := parseOpenAIModels(body); err == nil {
				probe.Models = models
			}
		}
		return probe
	}
	return probe
}

// onboardGateInput carries everything evaluateOnboardGate needs.
// LMStudio/Ollama/Custom/OllamaCloud are nil when the method was not
// selected (or not probed).
type onboardGateInput struct {
	Methods     []string
	Env         map[string]string // candidate .env values as they would be written
	HomeDir     string            // OAuth credential file root; "" = user home
	LMStudio    *localModelResolution
	OllamaProbe *ollamaProbeResult
	Ollama      *localModelResolution
	Custom      *endpointProbe
	OllamaCloud *endpointProbe
}

type onboardGateResult struct {
	Problems []string // block completion; user returns to the form
	Warnings []string // shown on success; do not block
}

func evaluateOnboardGate(in onboardGateInput) onboardGateResult {
	var res onboardGateResult
	usable := make(map[string]bool)
	for _, m := range config.UsableProviders(in.Env, in.HomeDir) {
		usable[m] = true
	}

	anyUsable := false
	for _, m := range in.Methods {
		if usable[m] {
			anyUsable = true
			break
		}
	}
	if !anyUsable {
		res.Problems = append(res.Problems,
			"no usable model provider is configured yet — enter at least one model API key, complete a subscription login, or select a model that is actually loaded in a local server (LM Studio/Ollama). Placeholder values do not count:")
		for _, m := range in.Methods {
			res.Problems = append(res.Problems,
				fmt.Sprintf("  %s: %s", m, config.ProviderProblem(in.Env, in.HomeDir, m)))
		}
	}

	// Selected local providers must actually serve a model.
	if contains(in.Methods, methodLMStudioLocal) && in.LMStudio != nil && in.LMStudio.Warning != "" {
		res.Problems = append(res.Problems, in.LMStudio.Warning)
	}
	if contains(in.Methods, methodOllamaLocal) {
		if in.OllamaProbe != nil && len(in.OllamaProbe.ToolCapableModels) == 0 {
			res.Problems = append(res.Problems,
				ollamaUnusableError(*in.OllamaProbe, in.Env["OLLAMA_API_BASE"]).Error())
		} else if in.Ollama != nil && in.Ollama.Warning != "" {
			res.Problems = append(res.Problems, in.Ollama.Warning)
		}
	}

	// Endpoint probes: auth rejection blocks, the rest warns.
	res = appendEndpointVerdict(res, in, methodCustomOpenAIAPI, "CUSTOM_OPENAI_API_KEY", "CUSTOM_OPENAI_MODEL", in.Custom)
	res = appendEndpointVerdict(res, in, methodOllamaCloud, "OLLAMA_CLOUD_API_KEY", "OLLAMA_CLOUD_MODEL", in.OllamaCloud)

	// Selected-but-unusable methods that are not already blocking
	// (local/endpoint problems above cover their own cases) warn
	// when another method satisfies the minimum.
	if anyUsable {
		for _, m := range in.Methods {
			if usable[m] || m == methodLMStudioLocal || m == methodOllamaLocal {
				continue
			}
			res.Warnings = append(res.Warnings, fmt.Sprintf(
				"%s is selected but not usable yet (%s) — it stays enabled in .env; complete it later or re-run 'decepticon onboard --reset'.",
				m, config.ProviderProblem(in.Env, in.HomeDir, m)))
		}
		if problem := config.ProfileCoverageProblem(in.Env, in.HomeDir); problem != "" {
			res.Problems = append(res.Problems, problem)
		}
	}
	return res
}

func appendEndpointVerdict(res onboardGateResult, in onboardGateInput, method, keyField, modelField string, probe *endpointProbe) onboardGateResult {
	if !contains(in.Methods, method) || probe == nil {
		return res
	}
	switch {
	case probe.Status == http.StatusUnauthorized || probe.Status == http.StatusForbidden:
		res.Problems = append(res.Problems, fmt.Sprintf(
			"the %s endpoint answered HTTP %d — it rejected the entered %s. Check the key (and that it belongs to this endpoint), then continue.",
			method, probe.Status, keyField))
	case !probe.Reachable:
		res.Warnings = append(res.Warnings, fmt.Sprintf(
			"could not reach the %s endpoint from this host (%v) — keeping the configuration, since the endpoint may only be reachable from inside the Decepticon containers (container network / VPN). Verify it answers before the first run.",
			method, probe.Err))
	case probe.Status != http.StatusOK:
		res.Warnings = append(res.Warnings, fmt.Sprintf(
			"the %s endpoint answered HTTP %d on /models — keeping the configuration; some gateways do not implement /models. Verify the base URL and %s before the first run.",
			method, probe.Status, modelField))
	case len(probe.Models) > 0 && !contains(probe.Models, strings.TrimSpace(in.Env[modelField])):
		res.Warnings = append(res.Warnings, fmt.Sprintf(
			"%s %q is not in the endpoint's model list (%s) — keeping it, since gateways often serve unlisted aliases. Double-check the model id if the first call fails.",
			modelField, strings.TrimSpace(in.Env[modelField]), summarizeModels(probe.Models)))
	}
	return res
}

// probeEndpointAsync runs probeOpenAIEndpoint in the background so
// the custom and cloud probes overlap instead of stacking timeouts.
func probeEndpointAsync(base, key string) chan endpointProbe {
	ch := make(chan endpointProbe, 1)
	go func() { ch <- probeOpenAIEndpoint(localModelProbeClient, base, key) }()
	return ch
}
