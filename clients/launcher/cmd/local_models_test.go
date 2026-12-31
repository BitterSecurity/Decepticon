package cmd

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"
)

func TestLMStudioContainerRouteBlocksUnreachableModelBeforeEngagement(t *testing.T) {
	env := map[string]string{
		"DECEPTICON_AUTH_PRIORITY": "lmstudio_local",
		"LMSTUDIO_API_BASE":        "http://host.docker.internal:1234/v1",
		"LMSTUDIO_MODEL":           "fixture-model",
	}
	called := 0
	probe := func(_ context.Context, service string, command ...string) ([]byte, error) {
		called++
		if service != "litellm" || len(command) < 3 || command[0] != "python" {
			t.Fatalf("probe must run in LiteLLM, got %s %v", service, command)
		}
		return []byte("unreachable\n"), nil
	}
	err := verifyLMStudioContainerRoute(context.Background(), env, "", probe)
	if err == nil || !strings.Contains(err.Error(), "LiteLLM container") || !strings.Contains(err.Error(), "rootless Docker") || !strings.Contains(err.Error(), "host address") || !strings.Contains(err.Error(), "Serve on Local Network") || !strings.Contains(err.Error(), "API token") {
		t.Fatalf("expected container-reachability guidance, got %v", err)
	}
	if called != 1 {
		t.Fatalf("expected one container probe, got %d", called)
	}

	for _, status := range []string{"ready", "model_missing", "no_models"} {
		probe := func(context.Context, string, ...string) ([]byte, error) { return []byte(status + "\n"), nil }
		err := verifyLMStudioContainerRoute(context.Background(), env, "", probe)
		if (err == nil) != (status == "ready") {
			t.Fatalf("status %s: got %v", status, err)
		}
	}
	checks := 0
	probe = func(context.Context, string, ...string) ([]byte, error) {
		checks++
		if checks == 1 {
			return []byte("ready\n"), nil
		}
		return []byte("route_missing\n"), nil
	}
	if err := verifyLMStudioContainerRoute(context.Background(), env, "", probe); err == nil ||
		!strings.Contains(err.Error(), "LiteLLM has no route") {
		t.Fatalf("upstream-only success must not pass without a proxy route, got %v", err)
	}
	probe = func(context.Context, string, ...string) ([]byte, error) {
		return nil, errors.New("compose exec failed")
	}
	if err := verifyLMStudioContainerRoute(context.Background(), env, "", probe); err == nil {
		t.Fatal("compose exec failure must not admit the model route")
	}
}

func TestLMStudioContainerRouteSkippedWithoutSelection(t *testing.T) {
	env := map[string]string{"DECEPTICON_AUTH_PRIORITY": "anthropic_api"}
	err := verifyLMStudioContainerRoute(context.Background(), env, "", func(context.Context, string, ...string) ([]byte, error) {
		t.Fatal("LM Studio not selected; container probe must not run")
		return nil, nil
	})
	if err != nil {
		t.Fatal(err)
	}
}

func TestLMStudioProbesDoNotForwardCredentialsOnRedirect(t *testing.T) {
	python, err := exec.LookPath("python3")
	if err != nil {
		python, err = exec.LookPath("python")
	}
	if err != nil {
		t.Skip("Python is required to run the container probe scripts")
	}
	seen := make(chan string, 2)
	destination := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seen <- r.Header.Get("Authorization")
		_, _ = w.Write([]byte(`{"data":[{"id":"fixture-model"}]}`))
	}))
	defer destination.Close()
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Location", destination.URL+"/v1/models")
		w.WriteHeader(http.StatusFound)
	}))
	defer redirect.Close()
	t.Setenv("LMSTUDIO_API_BASE", redirect.URL+"/v1")
	t.Setenv("LMSTUDIO_API_KEY", "synthetic-lm-studio-token")
	t.Setenv("LITELLM_MASTER_KEY", "synthetic-proxy-key")
	for _, tc := range []struct {
		name   string
		script string
		want   string
	}{
		{"upstream", lmStudioContainerProbe, "unreachable"},
		{"proxy", strings.Replace(lmStudioProxyRouteProbe, "http://127.0.0.1:4000/v1/models", redirect.URL+"/v1/models", 1), "proxy_unreachable"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			// Bound Python process startup separately from the probe's own
			// HTTP timeout; Windows CI can take longer than three seconds to
			// start the interpreter under concurrent jobs.
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			out, err := exec.CommandContext(ctx, python, "-c", tc.script, "fixture-model").CombinedOutput()
			if err != nil || strings.TrimSpace(string(out)) != tc.want {
				t.Fatalf("probe result = %q, error = %v; want %q", out, err, tc.want)
			}
			select {
			case leaked := <-seen:
				t.Fatalf("probe followed redirect with authorization %q", leaked)
			default:
			}
		})
	}
}

func TestLMStudioContainerRouteOnlyBlocksPrimary(t *testing.T) {
	env := map[string]string{
		"LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
		"LMSTUDIO_MODEL":    "fixture-model",
		"ANTHROPIC_API_KEY": "sk-ant-" + strings.Repeat("a", 32),
	}
	env["DECEPTICON_AUTH_PRIORITY"] = "anthropic_api,lmstudio_local"
	if lmStudioIsPrimary(env, "") {
		t.Fatal("working cloud primary must not be blocked by an unavailable local fallback")
	}
	env["DECEPTICON_AUTH_PRIORITY"] = "lmstudio_local,anthropic_api"
	if !lmStudioIsPrimary(env, "") {
		t.Fatal("LM Studio primary must be blocked when it is unavailable")
	}
}

func TestLMStudioContainerRouteHonorsSessionModelOverride(t *testing.T) {
	env := map[string]string{
		"DECEPTICON_AUTH_PRIORITY": methodLMStudioLocal,
		"LMSTUDIO_API_BASE":        "http://host.docker.internal:1234/v1",
		"LMSTUDIO_MODEL":           "default-model",
	}
	cloud := effectiveSessionModel(" auth/cloud-model ", "lm_studio/process-model", "lm_studio/file-model")
	if cloud != "auth/cloud-model" {
		t.Fatalf("CLI flag should win, got %q", cloud)
	}
	if lmStudioIsPrimary(env, cloud) {
		t.Fatal("a cloud session model must not be blocked by the LM Studio default")
	}
	if err := verifyLMStudioContainerRoute(context.Background(), env, cloud, func(context.Context, string, ...string) ([]byte, error) {
		t.Fatal("cloud session must not probe LM Studio")
		return nil, nil
	}); err != nil {
		t.Fatal(err)
	}
	if got := effectiveSessionModel("", "auth/process-model", "auth/file-model"); got != "auth/process-model" {
		t.Fatalf("process environment should win over .env, got %q", got)
	}
	if got := effectiveSessionModel("", "", "auth/file-model"); got != "auth/file-model" {
		t.Fatalf(".env session model should be forwarded, got %q", got)
	}
	selected := "lm_studio/selected-model"
	if !lmStudioIsPrimary(env, selected) {
		t.Fatal("an explicit LM Studio model must be checked as primary")
	}
	probes := 0
	probe := func(_ context.Context, service string, command ...string) ([]byte, error) {
		probes++
		if service != "litellm" || len(command) != 4 || command[3] != "selected-model" {
			t.Fatalf("probe must use the selected model, got %s %v", service, command)
		}
		return []byte("ready\n"), nil
	}
	if err := verifyLMStudioContainerRoute(context.Background(), env, selected, probe); err != nil {
		t.Fatal(err)
	}
	if probes != 2 {
		t.Fatalf("expected upstream and proxy-route checks, got %d", probes)
	}
	probes = 0
	err := verifyLMStudioContainerRoute(context.Background(), env, selected, func(_ context.Context, _ string, command ...string) ([]byte, error) {
		probes++
		if len(command) != 4 || command[3] != "selected-model" {
			t.Fatalf("wrong selected model in route check: %v", command)
		}
		if probes == 1 {
			return []byte("ready\n"), nil
		}
		return []byte("route_missing\n"), nil
	})
	if err == nil || !strings.Contains(err.Error(), "LiteLLM has no route") {
		t.Fatalf("selected LM Studio model without a route must block: %v", err)
	}
}

// Opt-in network qualification. It checks the actual bridge path used by
// Compose, with a local image supplied by the caller so CI never pulls one.
func TestLMStudioContainerRouteBridgeQualification(t *testing.T) {
	image := os.Getenv("DECEPTICON_TEST_LMSTUDIO_BRIDGE_IMAGE")
	if image == "" {
		t.Skip("set DECEPTICON_TEST_LMSTUDIO_BRIDGE_IMAGE to a local Python image")
	}
	for _, tc := range []struct {
		bind      string
		wantError bool
	}{
		{bind: "127.0.0.1", wantError: true},
		{bind: "0.0.0.0", wantError: false},
	} {
		t.Run(tc.bind, func(t *testing.T) {
			listener, err := net.Listen("tcp", net.JoinHostPort(tc.bind, "0"))
			if err != nil {
				t.Fatal(err)
			}
			srv := httptest.NewUnstartedServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				_, _ = w.Write([]byte(`{"data":[{"id":"fixture-model"}]}`))
			}))
			srv.Listener = listener
			srv.Start()
			defer srv.Close()
			_, port, err := net.SplitHostPort(listener.Addr().String())
			if err != nil {
				t.Fatal(err)
			}
			env := map[string]string{
				"DECEPTICON_AUTH_PRIORITY": methodLMStudioLocal,
				"LMSTUDIO_API_BASE":        "http://host.docker.internal:" + port + "/v1",
				"LMSTUDIO_MODEL":           "fixture-model",
			}
			probe := func(ctx context.Context, service string, command ...string) ([]byte, error) {
				if service != "litellm" {
					t.Fatalf("wrong service %s", service)
				}
				if command[2] == lmStudioProxyRouteProbe {
					return []byte("ready\n"), nil // this case qualifies the bridge path only
				}
				args := []string{
					"run", "--rm", "--network", "bridge", "--add-host", "host.docker.internal:host-gateway",
					"-e", "LMSTUDIO_API_BASE=" + env["LMSTUDIO_API_BASE"],
					"-e", "LMSTUDIO_MODEL=" + env["LMSTUDIO_MODEL"],
					"--entrypoint", "python", image,
				}
				args = append(args, command[1:]...)
				return exec.CommandContext(ctx, "docker", args...).Output()
			}
			err = verifyLMStudioContainerRoute(context.Background(), env, "", probe)
			if (err != nil) != tc.wantError {
				t.Fatalf("container route error = %v, wantError=%v", err, tc.wantError)
			}
		})
	}
}

// lmStudioTestServer fakes LM Studio's OpenAI-compatible /models
// endpoint (mounted at both /models and /v1/models so tests can use
// either base shape) and records the path that was hit.
func lmStudioTestServer(t *testing.T, modelIDs []string, hitPath *string) *httptest.Server {
	t.Helper()
	handler := func(w http.ResponseWriter, r *http.Request) {
		if hitPath != nil {
			*hitPath = r.URL.Path
		}
		data := make([]map[string]string, 0, len(modelIDs))
		for _, id := range modelIDs {
			data = append(data, map[string]string{"id": id, "object": "model"})
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"object": "list", "data": data})
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/models", handler)
	mux.HandleFunc("/v1/models", handler)
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)
	return srv
}

func TestResolveLMStudioModel_AutoSelectsSoleLoadedModel(t *testing.T) {
	var hitPath string
	srv := lmStudioTestServer(t, []string{"llama-3.1-8b-instruct"}, &hitPath)

	// Entered model is the wizard's prefilled guess, not what's loaded.
	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", defaultLMStudioModel)
	if res.Model != "llama-3.1-8b-instruct" || !res.Changed {
		t.Errorf("expected auto-select of sole loaded model, got %+v", res)
	}
	if res.Warning != "" {
		t.Errorf("auto-select must not warn, got %q", res.Warning)
	}
	if !strings.Contains(res.Notice, "only loaded model") {
		t.Errorf("notice should explain automatic selection, got %q", res.Notice)
	}
	if hitPath != "/v1/models" {
		t.Errorf("base ending in /v1 should query /v1/models once, hit %q", hitPath)
	}
}

func TestResolveLMStudioModel_BaseWithoutV1(t *testing.T) {
	var hitPath string
	srv := lmStudioTestServer(t, []string{"qwen2.5-coder-7b-instruct"}, &hitPath)

	res := resolveLMStudioModel(srv.Client(), srv.URL+"/", defaultLMStudioModel)
	if res.Model != defaultLMStudioModel || res.Changed || res.Warning != "" || res.Notice != "" {
		t.Errorf("entered model is loaded: keep silently, got %+v", res)
	}
	if hitPath != "/v1/models" {
		t.Errorf("base without /v1 should query /v1/models, hit %q", hitPath)
	}
}

func TestResolveLMStudioModel_MultipleLoadedMismatchWarnsAndKeeps(t *testing.T) {
	srv := lmStudioTestServer(t, []string{"model-a", "model-b"}, nil)

	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", "model-c")
	if res.Model != "model-c" || res.Changed {
		t.Errorf("ambiguous mismatch must keep entered model, got %+v", res)
	}
	if !strings.Contains(res.Warning, "2 models") {
		t.Errorf("warning should report the served model count, got %q", res.Warning)
	}
}

func TestResolveLMStudioModel_NoModelLoadedWarnsDistinctly(t *testing.T) {
	srv := lmStudioTestServer(t, []string{}, nil)

	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", defaultLMStudioModel)
	if res.Model != defaultLMStudioModel || res.Changed {
		t.Errorf("no loaded model must keep entered model, got %+v", res)
	}
	if !strings.Contains(res.Warning, "no model loaded") {
		t.Errorf("reachable-but-empty must say so, got %q", res.Warning)
	}
	if strings.Contains(res.Warning, "connection failed") {
		t.Errorf("reachable-but-empty must not read as server-down, got %q", res.Warning)
	}
}

func TestResolveLMStudioModel_ServerDownWarnsAndKeeps(t *testing.T) {
	client := &http.Client{Timeout: 500 * time.Millisecond}
	res := resolveLMStudioModel(client, "http://127.0.0.1:1/v1", defaultLMStudioModel)
	if res.Model != defaultLMStudioModel || res.Changed {
		t.Errorf("unreachable server must keep entered model, got %+v", res)
	}
	if !strings.Contains(res.Warning, "LM Studio model discovery failed (connection failed)") {
		t.Errorf("server-down warning should be distinct, got %q", res.Warning)
	}
}

func TestResolveLMStudioModel_HTTPErrorReportsStatus(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "boom", http.StatusInternalServerError)
	}))
	t.Cleanup(srv.Close)

	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", defaultLMStudioModel)
	if !strings.Contains(res.Warning, "HTTP 500") || strings.Contains(res.Warning, "connection failed") {
		t.Errorf("HTTP error should report the response status, got %q", res.Warning)
	}
}

func TestResolveLMStudioModel_MalformedBodyReportsJSON(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("<html>oops</html>"))
	}))
	t.Cleanup(srv.Close)

	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", defaultLMStudioModel)
	if res.Model != defaultLMStudioModel || !strings.Contains(res.Warning, "expected a JSON model list") {
		t.Errorf("malformed body must warn and keep entered model, got %+v", res)
	}
}

func TestResolveLMStudioModel_TimeoutBoundsWait(t *testing.T) {
	prev := localModelDiscoveryTimeout
	localModelDiscoveryTimeout = 100 * time.Millisecond
	t.Cleanup(func() { localModelDiscoveryTimeout = prev })

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case <-time.After(5 * time.Second):
		case <-r.Context().Done():
		}
	}))
	t.Cleanup(srv.Close)

	start := time.Now()
	res := resolveLMStudioModel(srv.Client(), srv.URL+"/v1", defaultLMStudioModel)
	if elapsed := time.Since(start); elapsed > 2*time.Second {
		t.Errorf("discovery must respect its deadline, took %v", elapsed)
	}
	if !strings.Contains(res.Warning, "request timed out") {
		t.Errorf("timed-out discovery should warn as unreachable, got %q", res.Warning)
	}
}

func TestResolveOllamaModel_AutoSelectsSolePulledModel(t *testing.T) {
	var hitPath string
	mux := http.NewServeMux()
	mux.HandleFunc("/api/tags", func(w http.ResponseWriter, r *http.Request) {
		hitPath = r.URL.Path
		_ = json.NewEncoder(w).Encode(map[string]any{
			"models": []map[string]string{{"name": "qwen3-coder:30b"}},
		})
	})
	srv := httptest.NewServer(mux)
	t.Cleanup(srv.Close)

	// Base carrying an OpenAI-style /v1 suffix still maps to /api/tags.
	res := resolveOllamaModel(srv.Client(), srv.URL+"/v1", defaultOllamaModel)
	if res.Model != "qwen3-coder:30b" || !res.Changed {
		t.Errorf("expected auto-select of sole pulled model, got %+v", res)
	}
	if hitPath != "/api/tags" {
		t.Errorf("expected /api/tags, hit %q", hitPath)
	}
}

func TestResolveOllamaModel_ServerDownWarnsAndKeeps(t *testing.T) {
	client := &http.Client{Timeout: 500 * time.Millisecond}
	res := resolveOllamaModel(client, "http://127.0.0.1:1", defaultOllamaModel)
	if res.Model != defaultOllamaModel || res.Changed {
		t.Errorf("unreachable Ollama must keep entered model, got %+v", res)
	}
	if !strings.Contains(res.Warning, "Ollama model discovery failed (connection failed)") {
		t.Errorf("expected distinct server-down warning, got %q", res.Warning)
	}
}

func TestReconcileLocalModel_ServerCasingWins(t *testing.T) {
	res := reconcileLocalModel("LM Studio", "Qwen2.5-Coder-7B-Instruct",
		[]string{"qwen2.5-coder-7b-instruct", "other"}, nil, "hint")
	if res.Model != "qwen2.5-coder-7b-instruct" || !res.Changed {
		t.Errorf("expected server casing to win, got %+v", res)
	}
}

func TestNonPlaceholderValidator(t *testing.T) {
	validate := nonPlaceholder("LMSTUDIO_MODEL", "enter a loaded model id")

	for _, bad := range []string{"", "  ", "your-lmstudio-model-here", "<model>", "changeme"} {
		err := validate(bad)
		if err == nil {
			t.Errorf("expected rejection for %q", bad)
			continue
		}
		if !strings.Contains(err.Error(), "LMSTUDIO_MODEL") ||
			!strings.Contains(err.Error(), "enter a loaded model id") {
			t.Errorf("error should name field and hint, got %q", err)
		}
	}
	if err := validate("qwen2.5-coder-7b-instruct"); err != nil {
		t.Errorf("real model id must pass, got %v", err)
	}

	// Key fields share the validator: the rejected value must not be
	// echoed back into the terminal.
	keyValidate := nonPlaceholder("CUSTOM_OPENAI_API_KEY", "paste the real key")
	err := keyValidate("fake-secret-value")
	if err == nil {
		t.Fatal("expected rejection for placeholder key")
	}
	if strings.Contains(err.Error(), "fake-secret-value") {
		t.Errorf("validator must not echo the entered value, got %q", err)
	}
}

func TestModelDiscoveryDiagnosticsKeepValuesPrivate(t *testing.T) {
	const marker = "private-sentinel"
	for _, test := range []struct {
		name   string
		status int
		body   string
		want   string
	}{
		{"http", 403, marker, "HTTP 403"},
		{"invalid JSON", 200, marker, "JSON"},
		{"empty", 200, `{"data":[]}`, "no model loaded"},
		{"multiple", 200, `{"data":[{"id":"private-sentinel-a"},{"id":"private-sentinel-b"}]}`, "2 models"},
		{"sole", 200, `{"data":[{"id":"private-sentinel-a"}]}`, "only loaded model"},
		{"case", 200, `{"data":[{"id":"PRIVATE-SENTINEL"}]}`, "spelling"},
	} {
		t.Run(test.name, func(t *testing.T) {
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				w.WriteHeader(test.status)
				_, _ = w.Write([]byte(test.body))
			}))
			t.Cleanup(srv.Close)
			base := strings.Replace(srv.URL, "://", "://user:"+marker+"@", 1) + "/" + marker
			res := resolveLMStudioModel(srv.Client(), base, marker)
			message := res.Warning + res.Notice
			if strings.Contains(strings.ToLower(message), marker) || strings.Contains(message, srv.URL) || !strings.Contains(message, test.want) {
				t.Errorf("expected a value-free diagnostic containing %q", test.want)
			}
		})
	}
}

func TestProviderGateDiagnosticsKeepValuesPrivate(t *testing.T) {
	const marker = "private-sentinel"
	env := customEnv()
	env["CUSTOM_OPENAI_MODEL"] = marker
	env["OLLAMA_API_BASE"] = "http://" + marker + ".invalid"
	for _, probe := range []*endpointProbe{
		{Err: errors.New(marker)},
		{Reachable: true, Status: http.StatusOK, Models: []string{marker + "-other"}},
	} {
		got := evaluateOnboardGate(onboardGateInput{
			Methods: []string{methodCustomOpenAIAPI, methodOllamaLocal},
			Env:     env, HomeDir: t.TempDir(), Custom: probe,
			OllamaProbe: &ollamaProbeResult{},
		})
		messages := strings.Join(got.Warnings, " ") + strings.Join(got.Problems, " ")
		if len(got.Warnings) == 0 || !gateProblemsContain(got, "OLLAMA_API_BASE") || strings.Contains(messages, marker) {
			t.Error("provider gate must retain its warning and blocking error without input values")
		}
	}
}
