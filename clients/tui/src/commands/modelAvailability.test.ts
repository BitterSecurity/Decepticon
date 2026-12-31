import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import customCases from "../../../../runtime/quantum-agent/fixtures/custom_openai_cases.json";
import { configuredModelGroups, isConfiguredModel, modelEnvironment } from "./modelAvailability.js";

afterEach(() => vi.unstubAllEnvs());

const models = {
  Anthropic: ["anthropic/claude-sonnet-4-6"],
  OpenAI: ["openai/gpt-5.5"],
  ChatGPT: ["auth/gpt-6.1-sol"],
  Local: ["ollama_chat/qwen3-coder:30b"],
};

it("shows only configured routes and never includes credential text", () => {
  const secret = `sk-ant-${"a".repeat(40)}`;
  const groups = configuredModelGroups(models, { ANTHROPIC_API_KEY: secret });
  expect(groups).toEqual({ Anthropic: ["anthropic/claude-sonnet-4-6"] });
  expect(JSON.stringify(groups)).not.toContain(secret);
});

it("requires the OAuth opt-in and excludes placeholder keys", () => {
  expect(isConfiguredModel("auth/gpt-6.1-sol", {})).toBe(false);
  expect(isConfiguredModel("auth/gpt-6.1-sol", { DECEPTICON_AUTH_CHATGPT: "true" })).toBe(true);
  expect(isConfiguredModel("anthropic/claude-sonnet-4-6", { ANTHROPIC_API_KEY: "your-anthropic-key-here" })).toBe(false);
  expect(isConfiguredModel("anthropic/claude-sonnet-4-6", { ANTHROPIC_API_KEY: `sk-ant-${"example".repeat(5)}` })).toBe(false);
});

it("preserves locally configured Ollama and custom endpoint IDs", () => {
  const groups = configuredModelGroups(models, { OLLAMA_API_BASE: "http://localhost:11434", OLLAMA_MODEL: "qwen3-coder:30b",
    CUSTOM_OPENAI_API_BASE: "http://localhost:9000/v1", CUSTOM_OPENAI_API_KEY: "x".repeat(30),
    DECEPTICON_LITELLM_MODELS: "custom/my-model" });
  expect(groups.Local).toEqual(["ollama_chat/qwen3-coder:30b"]);
  expect(groups["Configured custom / local"]).toContain("custom/my-model");
});

it("rejects every shared placeholder form in keys", () => {
  for (const key of ["none", "null", "-", "n/a", "na", "todo", "replace_me", "your-anthropic-key", "sk-ant-model-here",
    "__ANTHROPIC_API_KEY__", "sk-ant-__MODEL__", "<your anthropic key>", `sk-ant-${"placeholder".repeat(3)}`,
    `sk-ant-${"not-used".repeat(4)}`, `sk-ant-${"dummy".repeat(6)}`, `sk-ant-${"fake".repeat(7)}`,
    `sk-ant-${"changeme".repeat(4)}`, `sk-ant-${"replace-me".repeat(3)}`]) {
    expect(isConfiguredModel("anthropic/claude-sonnet-4-6", { ANTHROPIC_API_KEY: key }), key).toBe(false);
  }
});

it("blocks LM Studio when a real base sits next to a placeholder model", () => {
  // The shipped-template shape behind first-response drop-off.
  const template = { LMSTUDIO_API_BASE: "http://localhost:1234/v1", LMSTUDIO_MODEL: "your-lmstudio-model-here",
    DECEPTICON_MODEL: "lm_studio/qwen2.5-coder-7b-instruct" };
  expect(isConfiguredModel("lm_studio/qwen2.5-coder-7b-instruct", template)).toBe(false);
  expect(configuredModelGroups(models, template)).toEqual({});
  // Placeholder base + real model is equally unconfigured.
  expect(isConfiguredModel("lm_studio/qwen2.5-coder-7b-instruct",
    { LMSTUDIO_API_BASE: "your-lmstudio-base-here", LMSTUDIO_MODEL: "qwen2.5-coder-7b-instruct",
      DECEPTICON_MODEL: "lm_studio/qwen2.5-coder-7b-instruct" })).toBe(false);
  // Base only (empty model) and model only (empty base) stay configured.
  expect(isConfiguredModel("lm_studio/qwen2.5-coder-7b-instruct",
    { LMSTUDIO_API_BASE: "http://localhost:1234/v1", DECEPTICON_MODEL: "lm_studio/qwen2.5-coder-7b-instruct" })).toBe(true);
  expect(isConfiguredModel("lm_studio/my-loaded-model",
    { LMSTUDIO_MODEL: "my-loaded-model", DECEPTICON_MODEL: "lm_studio/my-loaded-model" })).toBe(true);
  // A placeholder model id itself is never selectable.
  expect(isConfiguredModel("lm_studio/your-lmstudio-model-here",
    { LMSTUDIO_API_BASE: "http://localhost:1234/v1", DECEPTICON_MODEL: "lm_studio/your-lmstudio-model-here" })).toBe(false);
});

it("applies the same semantics to Ollama and llama.cpp", () => {
  expect(configuredModelGroups(models,
    { OLLAMA_API_BASE: "http://localhost:11434", OLLAMA_MODEL: "__OLLAMA_MODEL__" })).toEqual({});
  expect(configuredModelGroups(models,
    { OLLAMA_API_BASE: "<your ollama base>", OLLAMA_MODEL: "qwen3-coder:30b" })).toEqual({});
  // Base only keeps the default model; model only keeps the default base.
  expect(configuredModelGroups(models, { OLLAMA_API_BASE: "http://localhost:11434" })["Configured custom / local"])
    .toEqual(["ollama_chat/llama3.2"]);
  expect(configuredModelGroups(models, { OLLAMA_MODEL: "qwen3-coder:30b" }).Local)
    .toEqual(["ollama_chat/qwen3-coder:30b"]);
  expect(isConfiguredModel("llamacpp/qwen2.5-coder-7b-instruct-q4_k_m",
    { LLAMACPP_API_BASE: "http://localhost:8080/v1", LLAMACPP_MODEL: "your-llamacpp-model-here",
      DECEPTICON_MODEL: "llamacpp/qwen2.5-coder-7b-instruct-q4_k_m" })).toBe(false);
  expect(isConfiguredModel("llamacpp/qwen2.5-coder-7b-instruct-q4_k_m",
    { LLAMACPP_API_BASE: "http://localhost:8080/v1",
      DECEPTICON_MODEL: "llamacpp/qwen2.5-coder-7b-instruct-q4_k_m" })).toBe(true);
});

it("blocks custom, Ollama Cloud, and compat placeholders", () => {
  const custom = { CUSTOM_OPENAI_API_BASE: "http://localhost:9000/v1", CUSTOM_OPENAI_API_KEY: "x".repeat(30),
    DECEPTICON_LITELLM_MODELS: "custom/my-model" };
  expect(isConfiguredModel("custom/my-model", custom)).toBe(true);
  expect(isConfiguredModel("custom/my-model", { ...custom, CUSTOM_OPENAI_MODEL: "your-custom-model-here" })).toBe(false);
  expect(isConfiguredModel("custom/my-model", { ...custom, CUSTOM_OPENAI_MODEL: "my-model" })).toBe(true);
  expect(isConfiguredModel("custom/my-model", { ...custom, CUSTOM_OPENAI_API_BASE: "http://example.com/v1" })).toBe(false);

  const cloudKey = "x".repeat(30);
  expect(isConfiguredModel("ollama_cloud/kimi-k3", { OLLAMA_CLOUD_API_KEY: cloudKey })).toBe(true);
  expect(isConfiguredModel("ollama_cloud/kimi-k3",
    { OLLAMA_CLOUD_API_KEY: cloudKey, OLLAMA_CLOUD_MODEL: "your-ollama-cloud-model-here" })).toBe(false);
  expect(isConfiguredModel("ollama_cloud/kimi-k3",
    { OLLAMA_CLOUD_API_KEY: cloudKey, OLLAMA_CLOUD_API_BASE: "https://example.com" })).toBe(false);
  // Alternative key names: one real key outweighs a placeholder slot.
  expect(isConfiguredModel("ollama_cloud/kimi-k3",
    { OLLAMA_CLOUD_API_KEY: "your-ollama-cloud-key-here", OLLAMA_API_KEY: cloudKey, OLLAMA_CLOUD_MODEL: "kimi-k3" })).toBe(true);

  const compat = { OPENAI_COMPAT_GATEWAY_API_BASE: "http://localhost:4000/v1", OPENAI_COMPAT_GATEWAY_API_KEY: "x".repeat(30) };
  expect(configuredModelGroups(models, { ...compat, OPENAI_COMPAT_GATEWAY_MODEL: "your-gateway-model-here" })).toEqual({});
  // A placeholder tier model falls back to the real shared model.
  expect(configuredModelGroups(models,
    { ...compat, OPENAI_COMPAT_GATEWAY_MODEL_HIGH: "none", OPENAI_COMPAT_GATEWAY_MODEL: "shared/model" })["Configured custom / local"])
    .toEqual(["compat/shared/model"]);
  expect(configuredModelGroups(models,
    { ...compat, OPENAI_COMPAT_GATEWAY_API_BASE: "http://example.com/v1", OPENAI_COMPAT_GATEWAY_MODEL: "shared/model" })).toEqual({});
});

it("never offers placeholder dynamic model ids", () => {
  const groups = configuredModelGroups(models, {
    DECEPTICON_LITELLM_MODELS: "lm_studio/your-model-here,custom/real-model",
    CUSTOM_OPENAI_API_BASE: "http://localhost:9000/v1", CUSTOM_OPENAI_API_KEY: "x".repeat(30),
    VLLM_API_BASE: "http://localhost:8000/v1", VLLM_MODEL: "your-vllm-model-here",
  });
  expect(groups["Configured custom / local"]).toEqual(["custom/gpt-4o-mini", "custom/real-model"]);
});

it("requires real companion fields for Azure, Vertex, and Cloudflare", () => {
  const key = "k".repeat(40);
  expect(isConfiguredModel("azure/gpt-5.5", { AZURE_API_KEY: key, AZURE_API_BASE: "your-azure-endpoint-here" })).toBe(false);
  expect(isConfiguredModel("azure/gpt-5.5", { AZURE_API_KEY: key, AZURE_API_BASE: "https://<resource>.openai.azure.com" })).toBe(false);
  expect(isConfiguredModel("azure/gpt-5.5", { AZURE_API_KEY: key })).toBe(false);
  expect(isConfiguredModel("azure/gpt-5.5",
    { AZURE_API_KEY: key, AZURE_API_BASE: "https://my-resource.openai.azure.com" })).toBe(true);

  const credentials = "/home/user/.config/gcp/service-account.json";
  expect(isConfiguredModel("vertex_ai/claude-opus-4-7@latest",
    { GOOGLE_APPLICATION_CREDENTIALS: credentials, VERTEXAI_PROJECT: "your-gcp-project-id-here" })).toBe(false);
  expect(isConfiguredModel("vertex_ai/claude-opus-4-7@latest", { GOOGLE_APPLICATION_CREDENTIALS: credentials })).toBe(false);
  expect(isConfiguredModel("vertex_ai/claude-opus-4-7@latest", { VERTEXAI_PROJECT: "my-gcp-project" })).toBe(false);
  expect(isConfiguredModel("vertex_ai/claude-opus-4-7@latest",
    { GOOGLE_APPLICATION_CREDENTIALS: credentials, VERTEXAI_PROJECT: "my-gcp-project" })).toBe(true);

  expect(isConfiguredModel("cfgateway/anthropic/claude-opus-4-6",
    { CLOUDFLARE_AI_GATEWAY_API_KEY: key, CLOUDFLARE_AI_GATEWAY_API_BASE: "your-cloudflare-gateway-base-here" })).toBe(false);
  expect(isConfiguredModel("cfgateway/anthropic/claude-opus-4-6", { CLOUDFLARE_AI_GATEWAY_API_KEY: key })).toBe(false);
  expect(isConfiguredModel("cfgateway/anthropic/claude-opus-4-6",
    { CLOUDFLARE_AI_GATEWAY_API_KEY: key,
      CLOUDFLARE_AI_GATEWAY_API_BASE: "https://gateway.ai.cloudflare.com/v1/account/gateway/compat" })).toBe(true);
});

it("rejects placeholder OAuth env tokens", () => {
  expect(isConfiguredModel("auth/claude-sonnet-5",
    { DECEPTICON_AUTH_CLAUDE_CODE: "true", ANTHROPIC_OAUTH_TOKEN: "your-claude-oauth-token-here" })).toBe(false);
  expect(isConfiguredModel("auth/claude-sonnet-5",
    { DECEPTICON_AUTH_CLAUDE_CODE: "true", ANTHROPIC_OAUTH_TOKEN: "x".repeat(30) })).toBe(true);
  // Empty token stays neutral: the credential file lives on the host.
  expect(isConfiguredModel("auth/claude-sonnet-5", { DECEPTICON_AUTH_CLAUDE_CODE: "true" })).toBe(true);
  expect(isConfiguredModel("grok-sub/grok-4.3", { DECEPTICON_AUTH_GROK: "true" })).toBe(true);
  expect(isConfiguredModel("grok-sub/grok-4.3", {})).toBe(false);
  expect(isConfiguredModel("gemini-sub/gemini-2.5-pro",
    { DECEPTICON_AUTH_GEMINI: "true", GEMINI_ACCESS_TOKEN: "your-gemini-access-token-here" })).toBe(false);
  expect(isConfiguredModel("copilot/gpt-5.5",
    { DECEPTICON_AUTH_COPILOT: "true", COPILOT_ACCESS_TOKEN: "your-copilot-token-here",
      COPILOT_REFRESH_TOKEN: "x".repeat(30) })).toBe(true);
});

it("reads the mounted Compose config without returning keys in model choices", () => {
  const directory = mkdtempSync(join(tmpdir(), "model-config-test-"));
  const path = join(directory, ".env");
  const secret = `sk-ant-${"b".repeat(40)}`;
  writeFileSync(path, `ANTHROPIC_API_KEY=${secret}\n`);
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", path);
  try {
    expect(configuredModelGroups(models, modelEnvironment()).Anthropic).toEqual(["anthropic/claude-sonnet-4-6"]);
  } finally { rmSync(directory, { recursive: true, force: true }); }
});

it.each(customCases)("matches custom OpenAI discovery and explicit route availability ($#)", ({ env, route }) => {
  expect(configuredModelGroups({}, env)).toEqual(route ? { "Configured custom / local": [route] } : {});
  const explicit = { ...env, DECEPTICON_LITELLM_MODELS: "custom/extra" };
  expect(isConfiguredModel("custom/extra", explicit)).toBe(route !== null);
  expect(isConfiguredModel("custom/unlisted", env)).toBe(false);
});

it("rejects nested placeholder IDs even in explicit custom routes", () => {
  const env = { CUSTOM_OPENAI_API_BASE: "http://localhost:9000/v1", CUSTOM_OPENAI_API_KEY: "sk-local" };
  for (const id of ["custom/custom/none", "custom/CUSTOM/", "custom/custom/your-model"]) {
    expect(isConfiguredModel(id, { ...env, DECEPTICON_LITELLM_MODELS: id })).toBe(false);
  }
});

it("keeps the key length floor for vendor and compat routes", () => {
  const env = {
    OPENAI_API_KEY: "sk-local", ANTHROPIC_API_KEY: "sk-ant-local",
    OPENAI_COMPAT_GATEWAY_API_BASE: "http://localhost:9000/v1",
    OPENAI_COMPAT_GATEWAY_API_KEY: "sk-local", OPENAI_COMPAT_GATEWAY_MODEL: "qwen",
    DECEPTICON_LITELLM_MODELS: "compat/qwen",
  };
  expect(configuredModelGroups(models, env)).toEqual({});
});
