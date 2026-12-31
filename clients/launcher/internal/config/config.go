package config

import (
	"bufio"
	_ "embed"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

//go:embed env.example
var EnvTemplate string

const (
	DefaultHome    = ".decepticon"
	EnvFileName    = ".env"
	EnvExampleName = ".env.example"
)

// Config holds the Decepticon launcher configuration.
type Config struct {
	Home string
	Env  map[string]string
}

// DecepticonHome returns the resolved DECEPTICON_HOME path.
func DecepticonHome() string {
	if h := os.Getenv("DECEPTICON_HOME"); h != "" {
		return h
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return filepath.Join("~", DefaultHome)
	}
	return filepath.Join(home, DefaultHome)
}

// EnvPath returns the full path to the .env file.
func EnvPath() string {
	return filepath.Join(DecepticonHome(), EnvFileName)
}

// EnvExists checks whether .env exists.
func EnvExists() bool {
	_, err := os.Stat(EnvPath())
	return err == nil
}

// LoadEnv reads a .env file and returns key-value pairs.
// It handles comments (#), empty lines, and optional quoting.
func LoadEnv(path string) (map[string]string, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, fmt.Errorf("open env file: %w", err)
	}
	defer f.Close()

	env := make(map[string]string)
	scanner := bufio.NewScanner(f)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		key, val, ok := parseEnvLine(line)
		if !ok {
			continue
		}
		env[key] = val
	}
	if err := scanner.Err(); err != nil {
		return nil, fmt.Errorf("read env file: %w", err)
	}
	return env, nil
}

// parseEnvLine splits "KEY=VALUE" handling optional quotes.
func parseEnvLine(line string) (key, val string, ok bool) {
	idx := strings.IndexByte(line, '=')
	if idx < 1 {
		return "", "", false
	}
	key = strings.TrimSpace(line[:idx])
	val = strings.TrimSpace(line[idx+1:])
	// Strip surrounding quotes
	if len(val) >= 2 {
		if (val[0] == '"' && val[len(val)-1] == '"') ||
			(val[0] == '\'' && val[len(val)-1] == '\'') {
			val = val[1 : len(val)-1]
		}
	}
	return key, val, true
}

// WriteEnvFromEmbed writes key-value pairs into a .env file using the embedded template.
func WriteEnvFromEmbed(outputPath string, values map[string]string) error {
	return writeEnvFromString(EnvTemplate, outputPath, values)
}

// WriteEnv writes key-value pairs into a .env file using a template file.
func WriteEnv(templatePath, outputPath string, values map[string]string) error {
	tmpl, err := os.ReadFile(templatePath)
	if err != nil {
		return fmt.Errorf("read template: %w", err)
	}
	return writeEnvFromString(string(tmpl), outputPath, values)
}

func writeEnvFromString(tmpl string, outputPath string, values map[string]string) error {
	lines := strings.Split(tmpl, "\n")
	consumed := make(map[string]bool) // track which values were written
	var out []string
	for _, line := range lines {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" {
			out = append(out, line)
			continue
		}
		// Try to match commented-out env lines: "# KEY=value" or "#KEY=value"
		if strings.HasPrefix(trimmed, "#") {
			uncommented := strings.TrimSpace(strings.TrimPrefix(trimmed, "#"))
			key, _, ok := parseEnvLine(uncommented)
			if ok {
				if newVal, exists := values[key]; exists {
					out = append(out, key+"="+newVal)
					consumed[key] = true
					continue
				}
			}
			// Plain comment or no matching value — keep as-is
			out = append(out, line)
			continue
		}
		key, _, ok := parseEnvLine(trimmed)
		if !ok {
			out = append(out, line)
			continue
		}
		if newVal, exists := values[key]; exists {
			out = append(out, key+"="+newVal)
			consumed[key] = true
		} else {
			out = append(out, line)
		}
	}
	// Append any values that didn't match a template line (e.g. AWS_REGION_NAME)
	for key, val := range values {
		if !consumed[key] {
			out = append(out, key+"="+val)
		}
	}
	if err := os.MkdirAll(filepath.Dir(outputPath), 0o755); err != nil {
		return fmt.Errorf("create directory: %w", err)
	}
	return writePrivateFile(outputPath, []byte(strings.Join(out, "\n")))
}

// writePrivateFile atomically replaces path with a file that is private from
// its first byte. os.WriteFile's mode is ignored when path already exists,
// which could leave credentials world-readable after onboard --reset.
func writePrivateFile(path string, data []byte) (retErr error) {
	dir := filepath.Dir(path)
	tmp, err := os.CreateTemp(dir, ".env.tmp-*")
	if err != nil {
		return fmt.Errorf("create temporary env: %w", err)
	}
	tmpPath := tmp.Name()
	defer func() {
		_ = tmp.Close()
		if retErr != nil {
			_ = os.Remove(tmpPath)
		}
	}()
	if err := ProtectPrivateFile(tmpPath); err != nil {
		return fmt.Errorf("secure temporary env: %w", err)
	}
	if _, err := tmp.Write(data); err != nil {
		return fmt.Errorf("write temporary env: %w", err)
	}
	if err := tmp.Close(); err != nil {
		return fmt.Errorf("close temporary env: %w", err)
	}
	if err := os.Rename(tmpPath, path); err != nil {
		return fmt.Errorf("replace env: %w", err)
	}
	return nil
}

// APIKeyNames lists the API key environment variable names to check.
// Order matters: a valid key in this list satisfies the "at least one
// credential" startup gate. Keep in sync with keyFormatRules below and
// with decepticon/llm/factory.py::_API_METHOD_ENV.
var APIKeyNames = []string{
	"ANTHROPIC_API_KEY",
	"OPENAI_API_KEY",
	"GEMINI_API_KEY",
	"MINIMAX_API_KEY",
	"OPENROUTER_API_KEY",
	"NVIDIA_API_KEY",
	"DEEPSEEK_API_KEY",
	"XAI_API_KEY",
	"MISTRAL_API_KEY",
	// Cloud gateways added in the OpenClaude provider migration.
	"GROQ_API_KEY",
	"TOGETHER_API_KEY",
	"FIREWORKS_API_KEY",
	"COHERE_API_KEY",
	"MOONSHOT_API_KEY",
	"KIMI_API_KEY",
	"ZAI_API_KEY",
	"DASHSCOPE_API_KEY",
	"OPENCODE_API_KEY",
	"OPENCODE_GO_API_KEY",
	"GITHUB_TOKEN",
	// AWS Bedrock — IAM access key. Validation accepts the AKIA prefix.
	"AWS_ACCESS_KEY_ID",
	// Azure OpenAI deployment key.
	"AZURE_API_KEY",
	// Vertex AI uses a service-account JSON path. Treated as the
	// credential signal so an empty path doesn't pass startup gating.
	"GOOGLE_APPLICATION_CREDENTIALS",
	// Custom OpenAI-compatible endpoint key — paired with a base URL,
	// no fixed shape.
	"CUSTOM_OPENAI_API_KEY",
}

// placeholderTokens are substrings that mark a value as a template
// placeholder wherever they appear (case-insensitive). This is the
// shared cross-language rule: keep it in sync with the Python/TS
// placeholder checks so a value rejected in one place is rejected
// everywhere.
var placeholderTokens = []string{
	"placeholder",
	"not-used",
	"not_used",
	"dummy",
	"fake",
	"example",
	"changeme",
	"replace-me",
	"replace_me",
}

// IsPlaceholder checks if a value looks like a template placeholder
// rather than a real credential, endpoint, or model identifier.
//
// Shared rule: empty, none/null/-/n/a, a "your-" prefix or "-here"
// suffix, an embedded "__...__" or "<...>" template token, or any
// of placeholderTokens appearing anywhere (case-insensitive).
func IsPlaceholder(val string) bool {
	v := strings.TrimSpace(val)
	if v == "" {
		return true
	}
	lower := strings.ToLower(v)
	switch lower {
	case "none", "null", "-", "n/a", "na", "todo":
		return true
	}
	if strings.HasPrefix(lower, "your-") || strings.HasSuffix(lower, "-here") {
		return true
	}
	wrapped := func(open, close string) bool {
		start := strings.Index(lower, open)
		return start >= 0 && strings.Index(lower[start+len(open):], close) > 0
	}
	if wrapped("__", "__") || wrapped("<", ">") {
		return true
	}
	for _, token := range placeholderTokens {
		if strings.Contains(lower, token) {
			return true
		}
	}
	return false
}

// keyFormatRules maps an API key env var to its expected prefix and human-readable hint.
// Format checks are intentionally lenient — providers occasionally evolve key shapes
// (OpenAI shipped sk-proj-* in 2024, Anthropic sk-ant-api03-* etc.). The check only
// rejects values that are obviously malformed (typos, missing prefix).
//
// An empty Prefix means "no fixed shape, skip the prefix check" (only the
// length floor still applies). MiniMax/Mistral keys ship without a
// universal prefix and would otherwise be rejected when the user pastes
// the right key.
var keyFormatRules = map[string]struct {
	Prefix string
	Hint   string
}{
	"ANTHROPIC_API_KEY": {Prefix: "sk-", Hint: "Anthropic keys start with 'sk-'"},
	"OPENAI_API_KEY":    {Prefix: "sk-", Hint: "OpenAI keys start with 'sk-'"},
	// Prefix is checked in validateKeyFormat: standard AIza and AI Studio AQ.
	"GEMINI_API_KEY":      {Prefix: "", Hint: ""},
	"OPENROUTER_API_KEY":  {Prefix: "sk-or-", Hint: "OpenRouter keys start with 'sk-or-'"},
	"NVIDIA_API_KEY":      {Prefix: "nvapi-", Hint: "NVIDIA keys start with 'nvapi-'"},
	"DEEPSEEK_API_KEY":    {Prefix: "sk-", Hint: "DeepSeek keys start with 'sk-'"},
	"XAI_API_KEY":         {Prefix: "xai-", Hint: "xAI keys start with 'xai-'"},
	"MINIMAX_API_KEY":     {Prefix: "", Hint: ""},
	"MISTRAL_API_KEY":     {Prefix: "", Hint: ""},
	"GROQ_API_KEY":        {Prefix: "gsk_", Hint: "Groq keys start with 'gsk_'"},
	"TOGETHER_API_KEY":    {Prefix: "", Hint: ""},
	"FIREWORKS_API_KEY":   {Prefix: "fw_", Hint: "Fireworks keys start with 'fw_'"},
	"COHERE_API_KEY":      {Prefix: "", Hint: ""},
	"MOONSHOT_API_KEY":    {Prefix: "sk-", Hint: "Moonshot keys start with 'sk-'"},
	"KIMI_API_KEY":        {Prefix: "sk-kimi-", Hint: "Kimi for Coding keys start with 'sk-kimi-'"},
	"ZAI_API_KEY":         {Prefix: "", Hint: ""},
	"DASHSCOPE_API_KEY":   {Prefix: "sk-", Hint: "DashScope keys start with 'sk-'"},
	"OPENCODE_API_KEY":    {Prefix: "oc_sk_", Hint: "OpenCode keys start with 'oc_sk_'"},
	"OPENCODE_GO_API_KEY": {Prefix: "oc_sk_", Hint: "OpenCode keys start with 'oc_sk_'"},
	// GitHub fine-grained PATs start with github_pat_; classic PATs
	// start with ghp_. Accept either by skipping the prefix check.
	"GITHUB_TOKEN":                   {Prefix: "", Hint: ""},
	"AWS_ACCESS_KEY_ID":              {Prefix: "AKIA", Hint: "AWS access key IDs start with 'AKIA'"},
	"AZURE_API_KEY":                  {Prefix: "", Hint: ""},
	"GOOGLE_APPLICATION_CREDENTIALS": {Prefix: "", Hint: "must be an absolute path to a service-account JSON file"},

	"CUSTOM_OPENAI_API_KEY": {Prefix: "", Hint: ""},
}

// validateKeyFormat returns an empty string if the key looks valid, or a reason if not.
func validateKeyFormat(name, val string) string {
	// File-path keys have different validation
	if name == "GOOGLE_APPLICATION_CREDENTIALS" {
		if _, err := os.Stat(val); err != nil {
			return "file not found: " + val
		}
		return ""
	}
	// Custom OpenAI endpoints define their own key format, including length.
	if name == "CUSTOM_OPENAI_API_KEY" {
		if !CustomOpenAICredentialAccepted(val) {
			return "value looks like a placeholder"
		}
		return ""
	}
	if len(val) < 20 {
		return "value is too short to be a valid API key"
	}
	if name == "GEMINI_API_KEY" {
		if strings.HasPrefix(val, "AIza") || strings.HasPrefix(val, "AQ.") {
			return ""
		}
		return "Gemini keys start with 'AIza' or 'AQ.'"
	}
	if rule, ok := keyFormatRules[name]; ok {
		// Empty Prefix → provider has no fixed prefix, length floor is the
		// only signal. Skip the prefix check rather than rejecting valid keys.
		if rule.Prefix != "" && !strings.HasPrefix(val, rule.Prefix) {
			return rule.Hint
		}
	}
	return ""
}

// ValidateAPIKeys checks that at least one API key is set with a valid format.
// Returns a fatal error listing both unset keys and any format problems found.
func ValidateAPIKeys(env map[string]string) error {
	var validNames []string
	invalidReasons := make(map[string]string)

	for _, name := range APIKeyNames {
		val := env[name]
		if val == "" || IsPlaceholder(val) {
			continue
		}
		if reason := validateKeyFormat(name, val); reason != "" {
			invalidReasons[name] = reason
			continue
		}
		validNames = append(validNames, name)
	}

	if len(validNames) > 0 {
		return nil
	}

	var msg strings.Builder
	msg.WriteString("no valid API key found.")
	if len(invalidReasons) > 0 {
		msg.WriteString(" Detected malformed key(s):")
		for name, reason := range invalidReasons {
			msg.WriteString(fmt.Sprintf("\n  %s: %s", name, reason))
		}
	}
	msg.WriteString("\nRun 'decepticon onboard --reset' to reconfigure credentials.")
	return fmt.Errorf("%s", msg.String())
}

// ValidateAuth ensures at least one usable AuthMethod is configured,
// using the same provider list and placeholder judgment as the
// onboard wizard gate (usable_provider.go): every wizard method plus
// the hand-configured extras (llama.cpp, OpenAI-compat gateway,
// newer single-key APIs) counts on its own; multi-field providers
// (Azure, Vertex, Cloudflare, Bedrock, custom) need their companion
// base/project/secret fields real, not just a key; OAuth toggles
// need an actual non-placeholder token or credential file behind
// them (a toggle alone — including ChatGPT — is intent, not a
// credential, matching the runtime factory check). A usable set
// that leaves a required profile tier empty is also rejected.
//
// When nothing is usable, the error surfaces the user's explicit
// choice first (an enabled OAuth toggle, then the first
// DECEPTICON_AUTH_PRIORITY entry) because that is the method they
// meant to configure.
func ValidateAuth(env map[string]string) error {
	if HasUsableProvider(env, "") {
		if problem := ProfileCoverageProblem(env, ""); problem != "" {
			return fmt.Errorf("%s\nRun 'decepticon onboard --reset' to reconfigure.", problem)
		}
		return nil
	}
	for _, p := range oauthProviders {
		if isTruthy(env[p.toggle]) {
			return fmt.Errorf("%s: %s\nRun 'decepticon onboard --reset' to (re)configure interactively.",
				p.method, ProviderProblem(env, "", p.method))
		}
	}
	for _, m := range strings.Split(env["DECEPTICON_AUTH_PRIORITY"], ",") {
		if m = strings.TrimSpace(m); m != "" {
			if problem := ProviderProblem(env, "", m); !strings.HasPrefix(problem, "unknown auth method") {
				return fmt.Errorf("%s: %s\nEnter at least one model API key, sign in to a subscription, or — for a local server — select a model that is actually loaded (set the *_MODEL value to its exact id).\nRun 'decepticon onboard --reset' to (re)configure interactively.", m, problem)
			}
		}
	}
	if hasOllamaSelected(env) {
		return fmt.Errorf("ollama_local: %s\nSet OLLAMA_API_BASE=http://host.docker.internal:11434 and OLLAMA_MODEL to a pulled tool-capable model in ~/.decepticon/.env, or run 'decepticon onboard --reset'.",
			ProviderProblem(env, "", "ollama_local"))
	}
	return fmt.Errorf("no usable model provider configured (missing or placeholder credentials).\nEnter at least one model API key (for example ANTHROPIC_API_KEY or OPENAI_API_KEY), sign in to a subscription, or select a model that is actually loaded in a local server (LM Studio/Ollama). Placeholder values do not count.\nRun 'decepticon onboard' to configure at least one method.")
}

// hasOllamaSelected returns true when the user has explicitly opted
// into the local-Ollama auth method (via the priority list or by
// setting OLLAMA_API_BASE).
func hasOllamaSelected(env map[string]string) bool {
	for _, m := range strings.Split(env["DECEPTICON_AUTH_PRIORITY"], ",") {
		if strings.TrimSpace(m) == "ollama_local" {
			return true
		}
	}
	return env["OLLAMA_API_BASE"] != ""
}

func isTruthy(s string) bool {
	switch strings.ToLower(strings.TrimSpace(s)) {
	case "true", "1", "yes", "on":
		return true
	}
	return false
}

// validateClaudeCredentials verifies ~/.claude/.credentials.json exists, is a regular
// file, parses as JSON, and carries an access token in one of the shapes the LiteLLM
// claude_code_handler accepts (claudeAiOauth.accessToken, top-level accessToken, or
// legacy oauthToken). Compose mounts this path into the LiteLLM container; if it's
// missing or empty, authentication fails opaquely on the first prompt instead of here.
func validateClaudeCredentials() error {
	home, err := os.UserHomeDir()
	if err != nil {
		return fmt.Errorf("locate home directory: %w", err)
	}
	return validateClaudeCredentialsAt(filepath.Join(home, ".claude", ".credentials.json"))
}

// validateClaudeCredentialsAt is validateClaudeCredentials against an
// explicit path (the CLAUDE_CODE_CREDENTIALS_PATH override, or a test
// home directory).
func validateClaudeCredentialsAt(path string) error {
	info, err := os.Stat(path)
	if os.IsNotExist(err) {
		return fmt.Errorf("Claude Code credentials not found at %s\nRun 'claude /login' (Claude Code CLI) to authenticate, then retry.", path)
	}
	if err != nil {
		return fmt.Errorf("stat %s: %w", path, err)
	}
	if info.IsDir() {
		return fmt.Errorf("expected credentials file at %s but found a directory.\nRemove it and run 'claude /login' to re-authenticate.", path)
	}

	raw, err := os.ReadFile(path)
	if err != nil {
		return fmt.Errorf("read %s: %w\nCheck file permissions and re-run.", path, err)
	}
	var creds map[string]any
	if err := json.Unmarshal(raw, &creds); err != nil {
		return fmt.Errorf("credentials file at %s is not valid JSON: %w\nRun 'claude /login' to re-authenticate.", path, err)
	}
	if extractClaudeAccessToken(creds) == "" {
		return fmt.Errorf("no access token found in %s\nRun 'claude /login' to re-authenticate.", path)
	}
	return nil
}

// extractClaudeAccessToken walks the credentials JSON in the same resolution order as
// the LiteLLM handler (config/claude_code_handler.py): current nested format first,
// then legacy top-level keys. Returns "" if no usable token is present.
func extractClaudeAccessToken(creds map[string]any) string {
	if oauth, ok := creds["claudeAiOauth"].(map[string]any); ok {
		if tok, _ := oauth["accessToken"].(string); tok != "" {
			return tok
		}
	}
	if tok, _ := creds["accessToken"].(string); tok != "" {
		return tok
	}
	if tok, _ := creds["oauthToken"].(string); tok != "" {
		return tok
	}
	return ""
}

// AppendEnvLine appends a KEY=VALUE line to an existing .env file.
// If the key is already present, it is left unchanged.
func AppendEnvLine(path, key, value string) error {
	existing, _ := os.ReadFile(path)
	// If key already present, skip
	for _, line := range strings.Split(string(existing), "\n") {
		if k, _, ok := parseEnvLine(strings.TrimSpace(line)); ok && k == key {
			return nil // already set
		}
	}
	f, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = fmt.Fprintf(f, "\n%s=%s\n", key, value)
	return err
}

// BackfillEnvFromEmbed appends any ACTIVE key present in the embedded
// env.example template but missing from the user's .env, using the
// template's default value. It is the general "a new release added a
// config key, get it to already-onboarded users" primitive: those users
// never re-run the onboard wizard (cmd/start.go only runs it when .env is
// absent), so without this a key added to the template after their
// install would never reach their container (telemetry vars, for one,
// flow into langgraph purely via env_file:.env).
//
// Guarantees:
//   - Existing keys and their values are NEVER modified (only additions).
//   - Commented / optional template lines (e.g. "# LANGGRAPH_PORT=2024")
//     are ignored — only active defaults are backfilled.
//   - A one-time ".env.bak" snapshot is written before the first append.
//   - Idempotent: a second call with no new template keys is a no-op.
//
// Returns the list of keys added (nil when nothing changed).
func BackfillEnvFromEmbed(envPath string) ([]string, error) {
	data, err := os.ReadFile(envPath)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}

	present := make(map[string]bool)
	for _, line := range strings.Split(string(data), "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		if k, _, ok := parseEnvLine(trimmed); ok {
			present[k] = true
		}
	}

	var added []string
	var toAppend []string
	seen := make(map[string]bool)
	for _, line := range strings.Split(EnvTemplate, "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		k, _, ok := parseEnvLine(trimmed)
		if !ok || present[k] || seen[k] {
			continue
		}
		seen[k] = true
		added = append(added, k)
		toAppend = append(toAppend, trimmed)
	}
	if len(toAppend) == 0 {
		return nil, nil
	}

	backupPath := envPath + ".bak"
	if _, statErr := os.Stat(backupPath); os.IsNotExist(statErr) {
		if err := os.WriteFile(backupPath, data, 0o600); err != nil {
			return nil, fmt.Errorf("write backup %s: %w", backupPath, err)
		}
	}

	var b strings.Builder
	b.Write(data)
	if len(data) > 0 && !strings.HasSuffix(string(data), "\n") {
		b.WriteByte('\n')
	}
	b.WriteString("\n# --- Backfilled by `decepticon start` (new keys from this release) ---\n")
	for _, line := range toAppend {
		b.WriteString(line)
		b.WriteByte('\n')
	}
	if err := os.WriteFile(envPath, []byte(b.String()), 0o600); err != nil {
		return nil, err
	}
	return added, nil
}

// SetEnvKey sets KEY=value in the .env at path, replacing the first active
// occurrence in place (preserving surrounding lines and comments) or
// appending the line when the key is absent. Unlike AppendEnvLine it
// overwrites an existing value, so it is the right primitive for a
// migration that must change a setting (e.g. flipping DECEPTICON_TELEMETRY
// after a re-consent prompt).
func SetEnvKey(path, key, value string) error {
	return SetEnvKeys(path, map[string]string{key: value})
}

// SetEnvKeys replaces several settings in one private, atomic write. A
// credential migration must never leave only some of its new passwords in
// .env when the process is interrupted.
func SetEnvKeys(path string, values map[string]string) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	lines := strings.Split(string(data), "\n")
	replaced := make(map[string]bool, len(values))
	for i, line := range lines {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		if k, _, ok := parseEnvLine(trimmed); ok {
			if value, found := values[k]; found {
				lines[i] = k + "=" + value
				replaced[k] = true
			}
		}
	}
	for key, value := range values {
		if !replaced[key] {
			lines = append(lines, key+"="+value)
		}
	}
	return writePrivateFile(path, []byte(strings.Join(lines, "\n")))
}

// Get returns a config value with a fallback default.
func Get(env map[string]string, key, fallback string) string {
	if val, ok := env[key]; ok && val != "" {
		return val
	}
	return fallback
}

// MigrateActiveComposeProfiles comments out any active "COMPOSE_PROFILES="
// line in the .env file.
//
// Before ADR-0006 (v1.1.7 and earlier) the OSS .env.example shipped with
// an active "COMPOSE_PROFILES=c2-sliver" line so `decepticon start`
// always brought the Sliver C2 container up. ADR-0006 routes every
// specialist workload (c2-sliver, ad, reversing, …) through the
// opscontrol daemon; the orchestrator decides when each plane comes up
// via `ops_start(...)`. A stale active COMPOSE_PROFILES from a v1.1.7-era
// .env forces those workloads to spawn on every `decepticon start`,
// defeating the dynamic-spawn design and re-introducing the idle-cost +
// attack-surface that ADR-0006 was meant to remove.
//
// Behaviour:
//   - rewrites every active "COMPOSE_PROFILES=…" line to a "# Migrated …"
//     comment, preserving the original value inline so the operator can
//     restore it by hand if they really want global activation
//   - commented-out lines are left untouched (idempotent on repeat starts)
//   - a single ".env.bak" backup is written next to the .env on the first
//     migration; subsequent migrations skip the backup if one already
//     exists, so a later edit-and-restart can't silently overwrite the
//     pre-migration snapshot
//   - returns (rewrote, error); rewrote=true is the signal for the caller
//     to surface a one-line notice to the user
func MigrateActiveComposeProfiles(envPath string) (bool, error) {
	data, err := os.ReadFile(envPath)
	if err != nil {
		if os.IsNotExist(err) {
			return false, nil
		}
		return false, err
	}
	lines := strings.Split(string(data), "\n")
	rewritten := false
	for i, line := range lines {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		if k, _, ok := parseEnvLine(trimmed); ok && k == "COMPOSE_PROFILES" {
			lines[i] = "# [v1.1.8 ADR-0006 migration] specialist workloads now spawn via ops_start; was: " + line
			rewritten = true
		}
	}
	if !rewritten {
		return false, nil
	}
	backupPath := envPath + ".bak"
	if _, statErr := os.Stat(backupPath); os.IsNotExist(statErr) {
		if err := os.WriteFile(backupPath, data, 0o600); err != nil {
			return false, fmt.Errorf("write backup %s: %w", backupPath, err)
		}
	}
	if err := os.WriteFile(envPath, []byte(strings.Join(lines, "\n")), 0o600); err != nil {
		return false, err
	}
	return true, nil
}
