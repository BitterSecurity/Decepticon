package config

import (
	"embed"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"sync"
)

//go:embed role_model_catalog.json
var roleModelCatalogFS embed.FS

type catalogMethod struct {
	Models map[string]string `json:"models"`
}

type catalogRole struct {
	Tier string `json:"tier"`
}

type roleModelCatalog struct {
	DefaultPriority []string                 `json:"default_priority"`
	Methods         map[string]catalogMethod `json:"methods"`
	Roles           map[string]catalogRole   `json:"roles"`
}

var (
	catalogOnce sync.Once
	catalogData roleModelCatalog
	catalogErr  error
)

func loadRoleModelCatalog() (roleModelCatalog, error) {
	catalogOnce.Do(func() {
		raw, err := roleModelCatalogFS.ReadFile("role_model_catalog.json")
		if err != nil {
			catalogErr = err
			return
		}
		catalogErr = json.Unmarshal(raw, &catalogData)
	})
	return catalogData, catalogErr
}

// ProfileCoverageProblem returns "" when the usable methods in env can
// serve every tier the selected model profile requires. The tier and
// method tables come from role_model_catalog.json, the same catalog
// the runtime uses. An empty profile is eco, matching the config default.
func ProfileCoverageProblem(env map[string]string, homeDir string) string {
	catalog, err := loadRoleModelCatalog()
	if err != nil {
		return "role model catalog is unreadable"
	}
	profile := strings.ToLower(strings.TrimSpace(env["DECEPTICON_MODEL_PROFILE"]))
	if profile == "" {
		profile = "eco"
	}
	required, err := requiredTiers(catalog, profile)
	if err != nil {
		return err.Error()
	}
	methods := chainMethods(catalog, env, homeDir)
	var empty []string
	for _, tier := range []string{"high", "mid", "low"} {
		roles, needed := required[tier]
		if !needed {
			continue
		}
		if tierCovered(catalog, env, methods, tier) {
			continue
		}
		sort.Strings(roles)
		empty = append(empty, fmt.Sprintf("%s (roles: %s)", tier, strings.Join(roles, ", ")))
	}
	if len(empty) == 0 {
		return ""
	}
	inventory := strings.Join(methods, ", ")
	if inventory == "" {
		inventory = "<none>"
	}
	return fmt.Sprintf(
		"profile %q has no model for %s. Configured methods: [%s]. Add a provider that serves the missing tier, or change DECEPTICON_MODEL_PROFILE.",
		profile, strings.Join(empty, "; "), inventory)
}

func requiredTiers(catalog roleModelCatalog, profile string) (map[string][]string, error) {
	all := make([]string, 0, len(catalog.Roles))
	grouped := map[string][]string{}
	for role, spec := range catalog.Roles {
		all = append(all, role)
		grouped[spec.Tier] = append(grouped[spec.Tier], role)
	}
	switch profile {
	case "max":
		return map[string][]string{"high": all}, nil
	case "test":
		return map[string][]string{"low": all}, nil
	case "eco":
		return grouped, nil
	default:
		return nil, fmt.Errorf("unknown model profile %q", profile)
	}
}

func chainMethods(catalog roleModelCatalog, env map[string]string, homeDir string) []string {
	priority := catalog.DefaultPriority
	if raw := strings.TrimSpace(env["DECEPTICON_AUTH_PRIORITY"]); raw != "" {
		priority = nil
		for _, token := range strings.Split(raw, ",") {
			token = strings.ToLower(strings.TrimSpace(token))
			if token != "" {
				priority = append(priority, token)
			}
		}
	}
	var methods []string
	for _, method := range priority {
		if ProviderProblem(env, homeDir, method) == "" {
			methods = append(methods, method)
		}
	}
	if len(methods) > 0 {
		return methods
	}
	return UsableProviders(env, homeDir)
}

func tierCovered(catalog roleModelCatalog, env map[string]string, methods []string, tier string) bool {
	for _, method := range methods {
		if methodServesTier(catalog, env, method, tier) {
			return true
		}
	}
	return false
}

func methodServesTier(catalog roleModelCatalog, env map[string]string, method, tier string) bool {
	switch method {
	case "ollama_local":
		return localModel(env, "ollama_chat/", "OLLAMA_API_BASE", "OLLAMA_MODEL", "llama3.2") != ""
	case "ollama_cloud":
		return localModel(env, "ollama_cloud/", "OLLAMA_CLOUD_API_BASE", "OLLAMA_CLOUD_MODEL", "llama3.2", "OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY") != ""
	case "lmstudio_local":
		return localModel(env, "lm_studio/", "LMSTUDIO_API_BASE", "LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct") != ""
	case "llamacpp_local":
		return localModel(env, "llamacpp/", "LLAMACPP_API_BASE", "LLAMACPP_MODEL", "qwen2.5-coder-7b-instruct-q4_k_m") != ""
	case "custom_openai_api":
		return customOpenAIModel(env) != ""
	case "openai_compat_gateway_api":
		return compatGatewayModel(env, tier) != ""
	}
	spec, ok := catalog.Methods[method]
	if !ok {
		return false
	}
	return strings.TrimSpace(spec.Models[tier]) != ""
}

func localModel(env map[string]string, prefix, baseEnv, modelEnv, defaultModel string, extra ...string) string {
	watched := append([]string{baseEnv, modelEnv}, extra...)
	if hasExplicitPlaceholder(env, watched...) {
		return ""
	}
	base := realEnvValue(env, baseEnv)
	model := realEnvValue(env, modelEnv)
	key := ""
	for _, name := range extra {
		if realEnvValue(env, name) != "" {
			key = realEnvValue(env, name)
			break
		}
	}
	if base == "" && model == "" && key == "" {
		return ""
	}
	if model == "" {
		model = defaultModel
	}
	return prefix + model
}

func customOpenAIModel(env map[string]string) string {
	if hasExplicitPlaceholder(env, "CUSTOM_OPENAI_API_BASE", "CUSTOM_OPENAI_MODEL", "CUSTOM_OPENAI_API_KEY") {
		return ""
	}
	base := realEnvValue(env, "CUSTOM_OPENAI_API_BASE")
	model := realEnvValue(env, "CUSTOM_OPENAI_MODEL")
	if base == "" || model == "" {
		return ""
	}
	return cleanCustomModel(model)
}

func cleanCustomModel(model string) string {
	model = strings.TrimSpace(model)
	for strings.HasPrefix(strings.ToLower(model), "custom/") {
		model = model[len("custom/"):]
	}
	if IsPlaceholder(model) {
		return ""
	}
	return "custom/" + model
}

func compatGatewayModel(env map[string]string, tier string) string {
	if model := cleanCompatModel(env["OPENAI_COMPAT_GATEWAY_MODEL_"+strings.ToUpper(tier)]); model != "" {
		return model
	}
	return cleanCompatModel(env["OPENAI_COMPAT_GATEWAY_MODEL"])
}

func cleanCompatModel(value string) string {
	model := strings.TrimSpace(value)
	slug := model
	if strings.HasPrefix(strings.ToLower(model), "compat/") {
		slug = model[len("compat/"):]
	}
	if IsPlaceholder(slug) || strings.ContainsAny(slug, " \t\r\n") {
		return ""
	}
	if strings.HasPrefix(strings.ToLower(model), "compat/") {
		return model
	}
	return "compat/" + model
}

func realEnvValue(env map[string]string, name string) string {
	value := strings.TrimSpace(env[name])
	if IsPlaceholder(value) {
		return ""
	}
	return value
}

func hasExplicitPlaceholder(env map[string]string, names ...string) bool {
	for _, name := range names {
		value := strings.TrimSpace(env[name])
		if value != "" && IsPlaceholder(value) {
			return true
		}
	}
	return false
}
