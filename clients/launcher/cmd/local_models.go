package cmd

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// Local-endpoint model discovery for onboarding.
//
// The wizard prefills a plausible LM Studio model id, but the model a
// user actually loaded is whatever they picked in the LM Studio app —
// writing the prefilled id verbatim was a first-response dead end
// (server up, model not loaded, every call errors). After the form,
// we ask the entered endpoint which models it serves and reconcile:
//
//   - entered model is served        → keep it, say nothing
//   - exactly one model is served    → auto-select it, tell the user
//   - several served, entered absent → keep entered, warn with list
//   - none served (server reachable) → keep entered, warn to load one
//   - server unreachable             → keep entered, warn distinctly
//     (server not running vs. model not loaded are different fixes)
//
// The resolution feeds the onboarding completion gate
// (onboard_gate.go): a Warning blocks completion and returns the
// user to the form, so a selected local provider must actually
// serve a model before .env is written.

// localModelDiscoveryTimeout bounds the whole discovery (all
// candidate URLs together), so a dead endpoint adds at most this much
// latency after the form. Tests shrink it.
var localModelDiscoveryTimeout = 2 * time.Second

// localModelProbeClient is the HTTP client for discovery. The context
// deadline in discoverLocalModels is the real bound; the client
// timeout is a backstop.
var localModelProbeClient = &http.Client{Timeout: 2 * time.Second}

// localModelResolution is the outcome of reconciling the entered
// model against what the endpoint actually serves.
type localModelResolution struct {
	// Model is the id to write to .env.
	Model string
	// Changed is true when Model differs from what the user entered
	// (auto-selected sole loaded model, or server-side casing).
	Changed bool
	// Notice is a user-facing info line (auto-selection), or "".
	Notice string
	// Warning is a user-facing problem line, or "". The onboarding
	// gate blocks completion while it is non-empty.
	Warning string
}

// resolveLMStudioModel discovers models at base (OpenAI-compatible
// /models) and reconciles entered against them.
func resolveLMStudioModel(client *http.Client, base, entered string) localModelResolution {
	models, err := discoverLocalModels(client, base, lmStudioModelsURL, parseOpenAIModels)
	return reconcileLocalModel("LM Studio", base, entered, models, err,
		"start the LM Studio server (Developer tab → Start) and load a model, then continue the wizard")
}

// resolveOllamaModel discovers pulled models at base (/api/tags) and
// reconciles entered against them. Tool-capability strictness stays
// with the wizard-start probe (ollama_models.go); this only catches a
// base/model mismatch, e.g. after the user customized the base URL.
func resolveOllamaModel(client *http.Client, base, entered string) localModelResolution {
	models, err := discoverLocalModels(client, base, ollamaTagsURL, parseOllamaTags)
	return reconcileLocalModel("Ollama", base, entered, models, err,
		"start Ollama (OLLAMA_HOST=0.0.0.0:11434 ollama serve) and pull a model")
}

// discoverLocalModels tries each candidate URL for base (the entered
// host.docker.internal address is container-facing; from the host the
// same server is usually on 127.0.0.1 — see candidateProbeURLs) and
// returns the first model list that answers. All candidates share one
// deadline. The returned error is from the last candidate tried, the
// most host-meaningful one (e.g. connection refused on loopback
// rather than a DNS failure for host.docker.internal).
func discoverLocalModels(
	client *http.Client,
	base string,
	modelsURL func(string) string,
	parse func([]byte) ([]string, error),
) ([]string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), localModelDiscoveryTimeout)
	defer cancel()

	var lastErr error
	for _, candidate := range candidateProbeURLs(strings.TrimSpace(base)) {
		models, err := fetchModelList(ctx, client, modelsURL(candidate), parse)
		if err == nil {
			return models, nil
		}
		lastErr = err
		if ctx.Err() != nil {
			break
		}
	}
	return nil, lastErr
}

func fetchModelList(
	ctx context.Context,
	client *http.Client,
	endpoint string,
	parse func([]byte) ([]string, error),
) ([]string, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, nil)
	if err != nil {
		return nil, err
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 400 {
		return nil, fmt.Errorf("%s answered HTTP %d", endpoint, resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, ollamaProbeMaxBody))
	if err != nil {
		return nil, err
	}
	return parse(body)
}

// lmStudioModelsURL builds the OpenAI-compatible model-list URL for a
// base that may or may not already end in /v1.
func lmStudioModelsURL(base string) string {
	return appendURLPath(base, func(path string) string {
		if strings.HasSuffix(path, "/v1") {
			return path + "/models"
		}
		return path + "/v1/models"
	})
}

func ollamaTagsURL(base string) string {
	return appendURLPath(base, func(path string) string {
		// Ollama's native API lives at the root; a base copied from
		// an OpenAI-compatible setup may carry a trailing /v1.
		return strings.TrimSuffix(path, "/v1") + "/api/tags"
	})
}

// appendURLPath rewrites base's path via fn, dropping any query or
// fragment. Unparseable bases fall back to string concatenation so
// discovery still attempts something (and reports the failure).
func appendURLPath(base string, fn func(string) string) string {
	u, err := url.Parse(strings.TrimSpace(base))
	if err != nil || u.Host == "" {
		return fn(strings.TrimRight(strings.TrimSpace(base), "/"))
	}
	u.Path = fn(strings.TrimRight(u.Path, "/"))
	u.RawQuery = ""
	u.Fragment = ""
	return u.String()
}

type openAIModelsResponse struct {
	Data []struct {
		ID string `json:"id"`
	} `json:"data"`
}

func parseOpenAIModels(body []byte) ([]string, error) {
	var data openAIModelsResponse
	if err := json.Unmarshal(body, &data); err != nil {
		return nil, fmt.Errorf("parse model list: %w", err)
	}
	models := make([]string, 0, len(data.Data))
	for _, m := range data.Data {
		if id := strings.TrimSpace(m.ID); id != "" {
			models = append(models, id)
		}
	}
	return models, nil
}

func parseOllamaTags(body []byte) ([]string, error) {
	var data ollamaTagsResponse
	if err := json.Unmarshal(body, &data); err != nil {
		return nil, fmt.Errorf("parse model list: %w", err)
	}
	models := make([]string, 0, len(data.Models))
	for _, m := range data.Models {
		if name := strings.TrimSpace(m.Name); name != "" {
			models = append(models, name)
		}
	}
	return models, nil
}

// reconcileLocalModel is the pure decision step, separated from the
// network fetch so every branch is unit-testable without HTTP.
// startHint is the provider-specific "how to get a model served" fix.
func reconcileLocalModel(provider, base, entered string, models []string, fetchErr error, startHint string) localModelResolution {
	entered = strings.TrimSpace(entered)
	if fetchErr != nil {
		return localModelResolution{
			Model: entered,
			Warning: fmt.Sprintf(
				"could not reach %s at %s (%v) — keeping model %q. "+
					"Before continuing, %s.",
				provider, base, fetchErr, entered, startHint),
		}
	}
	for _, m := range models {
		if m == entered {
			return localModelResolution{Model: entered}
		}
	}
	// Same id, different casing: adopt the server's exact spelling.
	for _, m := range models {
		if strings.EqualFold(m, entered) {
			return localModelResolution{
				Model:   m,
				Changed: true,
				Notice: fmt.Sprintf(
					"%s serves %q (entered %q) — using the server's exact model id.",
					provider, m, entered),
			}
		}
	}
	switch len(models) {
	case 0:
		return localModelResolution{
			Model: entered,
			Warning: fmt.Sprintf(
				"%s is reachable at %s but has no model loaded — keeping model %q. "+
					"Load/pull a model, then continue (%s).",
				provider, base, entered, startHint),
		}
	case 1:
		return localModelResolution{
			Model:   models[0],
			Changed: true,
			Notice: fmt.Sprintf(
				"model %q is not loaded in %s; auto-selected the only loaded model %q.",
				entered, provider, models[0]),
		}
	default:
		return localModelResolution{
			Model: entered,
			Warning: fmt.Sprintf(
				"model %q is not among the models %s serves at %s (%s) — keeping %q. "+
					"Load that model, or go back and enter one of the served ids.",
				entered, provider, base, summarizeModels(models), entered),
		}
	}
}

// summarizeModels renders a model list for a warning, capped so a
// power user's library doesn't flood the terminal.
func summarizeModels(models []string) string {
	const maxShown = 8
	if len(models) <= maxShown {
		return strings.Join(models, ", ")
	}
	return strings.Join(models[:maxShown], ", ") +
		fmt.Sprintf(", … and %d more", len(models)-maxShown)
}
