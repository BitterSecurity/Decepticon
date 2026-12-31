package cmd

import (
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/BitterSecurity/Decepticon/clients/launcher/internal/config"
)

// The onboarding probe runs on the host, where 127.0.0.1 can reach an LM
// Studio server bound only to loopback. LiteLLM uses host.docker.internal
// from a bridge container; the same setup can fail every first model call.
// Check from the running proxy before marking the engagement started.
const lmStudioContainerProbe = `import json, os, sys, urllib.parse, urllib.request
base = os.environ.get("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1").rstrip("/")
model = sys.argv[1]
url = (base if base.endswith("/v1") else base + "/v1") + "/models"
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, message, headers, new_url):
        return None
try:
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise ValueError("invalid HTTP model endpoint")
    request = urllib.request.Request(url, headers={"Authorization": "Bearer " + os.environ.get("LMSTUDIO_API_KEY", "lm-studio")})
    with urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect()).open(request, timeout=3) as response:
        entries = json.load(response).get("data", [])
    models = [entry.get("id") for entry in entries if isinstance(entry, dict)]
    print("ready" if model in models else "model_missing" if models else "no_models")
except Exception:
    print("unreachable")
`

const lmStudioProxyRouteProbe = `import json, os, sys, urllib.request
model = sys.argv[1]
request = urllib.request.Request("http://127.0.0.1:4000/v1/models", headers={"Authorization": "Bearer " + os.environ["LITELLM_MASTER_KEY"]})
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, message, headers, new_url):
        return None
try:
    with urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect()).open(request, timeout=2) as response:
        entries = json.load(response).get("data", [])
    routes = [entry.get("id") for entry in entries if isinstance(entry, dict)]
    print("ready" if "lm_studio/" + model in routes else "route_missing")
except Exception:
    print("proxy_unreachable")
`

func effectiveSessionModel(flagValue, processValue, fileValue string) string {
	for _, value := range []string{flagValue, processValue, fileValue} {
		if model := strings.TrimSpace(value); model != "" {
			return model
		}
	}
	return ""
}

func verifyLMStudioContainerRoute(
	ctx context.Context,
	env map[string]string,
	sessionModel string,
	execCapture func(context.Context, string, ...string) ([]byte, error),
) error {
	sessionModel = strings.TrimSpace(sessionModel)
	if sessionModel != "" && !strings.HasPrefix(sessionModel, "lm_studio/") {
		return nil // the session selects another provider
	}
	if problem := config.ProviderProblem(env, "", methodLMStudioLocal); problem != "" {
		if sessionModel != "" {
			return fmt.Errorf("LM Studio session model is unavailable: %s", problem)
		}
		return nil // invalid or placeholder settings are excluded by the auth gate
	}
	priority := strings.TrimSpace(env["DECEPTICON_AUTH_PRIORITY"])
	if sessionModel == "" && priority != "" {
		selected := false
		for _, method := range strings.Split(priority, ",") {
			if strings.TrimSpace(method) == methodLMStudioLocal {
				selected = true
				break
			}
		}
		if !selected {
			return nil
		}
	}
	model := strings.TrimPrefix(sessionModel, "lm_studio/")
	if sessionModel == "" {
		model = strings.TrimPrefix(strings.TrimSpace(env["LMSTUDIO_MODEL"]), "lm_studio/")
	}
	if model == "" {
		return fmt.Errorf("LM Studio session model is empty; select an available model before starting")
	}
	probeCtx, cancel := context.WithTimeout(ctx, 6*time.Second)
	defer cancel()
	out, err := execCapture(probeCtx, "litellm", "python", "-c", lmStudioContainerProbe, model)
	if err != nil {
		return fmt.Errorf("cannot verify LM Studio from the LiteLLM container: %w", err)
	}
	switch strings.TrimSpace(string(out)) {
	case "ready":
		// A reachable upstream is insufficient when the proxy did not
		// register lm_studio/<model> from the selected .env settings.
		routes, routeErr := execCapture(probeCtx, "litellm", "python", "-c", lmStudioProxyRouteProbe, model)
		if routeErr != nil {
			return fmt.Errorf("cannot inspect the LM Studio route in the LiteLLM container: %w", routeErr)
		}
		switch strings.TrimSpace(string(routes)) {
		case "ready":
			return nil
		case "route_missing":
			return fmt.Errorf("LiteLLM has no route for LMSTUDIO_MODEL; check LMSTUDIO_API_BASE, LMSTUDIO_MODEL, and LMSTUDIO_API_KEY in .env, then restart")
		default:
			return fmt.Errorf("could not read LM Studio routes from the LiteLLM proxy")
		}
	case "no_models":
		return fmt.Errorf("LM Studio answered inside the LiteLLM container but listed no models; load a model in LM Studio, then retry")
	case "model_missing":
		return fmt.Errorf("LM Studio did not list the configured LMSTUDIO_MODEL inside the LiteLLM container; select an available model with 'decepticon onboard --reset', then retry")
	case "unreachable":
		return fmt.Errorf("LM Studio is not reachable from the LiteLLM container; check LMSTUDIO_API_BASE and the server bind. With rootless Docker, host.docker.internal may be isolated; use a host address the container can reach. If 'Serve on Local Network' is needed, require an LM Studio API token and set LMSTUDIO_API_KEY in .env, then retry")
	default:
		return fmt.Errorf("LM Studio model probe inside the LiteLLM container returned an unrecognized result")
	}
}

func lmStudioIsPrimary(env map[string]string, sessionModel string) bool {
	if sessionModel = strings.TrimSpace(sessionModel); sessionModel != "" {
		return strings.HasPrefix(sessionModel, "lm_studio/")
	}
	if priority := strings.TrimSpace(env["DECEPTICON_AUTH_PRIORITY"]); priority != "" {
		for _, method := range strings.Split(priority, ",") {
			method = strings.TrimSpace(method)
			if config.ProviderProblem(env, "", method) == "" {
				return method == methodLMStudioLocal
			}
		}
		return false
	}
	usable := config.UsableProviders(env, "")
	return len(usable) == 1 && usable[0] == methodLMStudioLocal
}
