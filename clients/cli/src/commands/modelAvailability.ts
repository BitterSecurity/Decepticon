import { readFileSync } from "node:fs";
import { join } from "node:path";
import { parseEnv } from "node:util";
import { CONFIGURED_MODEL_ROUTES } from "./configuredModelRoutes.js";

type Environment = Readonly<Record<string, string | undefined>>;

// The CLI container receives its owner's home mount, but deliberately does not
// receive the provider env_file. Read only the local config used by Compose;
// never log or return credential values.
export function modelEnvironment(): Environment {
  const path = process.env.DECEPTICON_COMPOSE_ENV_FILE
    ?? join(process.env.DECEPTICON_HOME ?? "/decepticon-home", ".env");
  let configured: Record<string, string | undefined> = {};
  try { configured = parseEnv(readFileSync(path, "utf8")); }
  catch { /* Standalone CLI: fall back to its process environment. */ }
  return { ...configured, ...process.env };
}

// Shared placeholder rule (kept identical across languages): empty,
// none/null/-/n/a, a your- prefix or -here suffix, a __...__ or <...>
// form, or a placeholder token anywhere in the value, all
// case-insensitive. Template .env files ship values such as
// your-lmstudio-model-here next to a real local base URL; treating those
// as configured sends the first request to a model that does not exist.
const PLACEHOLDER_TOKENS = ["placeholder", "not-used", "not_used", "dummy", "fake", "example", "changeme", "replace-me", "replace_me"];

function isPlaceholder(value: string | undefined): boolean {
  const lower = value?.trim().toLowerCase() ?? "";
  if (!lower || ["none", "null", "-", "n/a", "na", "todo"].includes(lower)) return true;
  if (lower.startsWith("your-") || lower.endsWith("-here")) return true;
  // __...__ / <...> forms, with non-empty content, anywhere in the value
  // so lm_studio/__LMSTUDIO_MODEL__ is caught as well.
  const wrapped = (open: string, close: string) => {
    const start = lower.indexOf(open);
    return start >= 0 && lower.indexOf(close, start + open.length) > start + open.length;
  };
  if (wrapped("__", "__") || wrapped("<", ">")) return true;
  return PLACEHOLDER_TOKENS.some((token) => lower.includes(token));
}

// Placeholder check for a model env value that may already carry its
// provider prefix (lm_studio/none is as much a placeholder as none).
function isPlaceholderModel(value: string | undefined, prefixes: readonly string[] = []): boolean {
  const text = value?.trim() ?? "";
  if (isPlaceholder(text)) return true;
  const lower = text.toLowerCase();
  return prefixes.some((prefix) => lower.startsWith(prefix) && isPlaceholder(text.slice(prefix.length)));
}

// Placeholder check for a full provider/model id: the model part after
// the first "/" must not be a placeholder either, so a placeholder model
// is never offered as a selectable route.
function isPlaceholderModelId(id: string): boolean {
  const slash = id.indexOf("/");
  return isPlaceholder(id) || (slash >= 0 && isPlaceholder(id.slice(slash + 1)));
}

function present(value: string | undefined, name: string): boolean {
  const text = value?.trim() ?? "";
  if (isPlaceholder(text)) return false;
  if (name === "CUSTOM_OPENAI_API_KEY") return true; // The custom server defines the key format.
  if (name.startsWith("DECEPTICON_AUTH_")) return /^(true|1|yes|on)$/i.test(text);
  if (/(API_KEY|_TOKEN|SECRET_ACCESS_KEY)$/.test(name)) return text.length >= 24;
  return true;
}

function has(env: Environment, name: string): boolean { return present(env[name], name); }

// State of one env field. "empty" (unset or blank) is neutral: a local
// provider with only a real base falls back to its default model, and one
// with only a real model uses the default base. An explicitly set
// placeholder is not neutral — it blocks the whole provider, because a
// real base URL next to a placeholder model is an unfinished template,
// not a working setup. A non-placeholder value that still fails present()
// (e.g. a too-short key) is neutral here; callers that require that field
// check for "real" explicitly.
type FieldState = "empty" | "placeholder" | "real";

function fieldState(env: Environment, name: string, modelPrefixes: readonly string[] = []): FieldState {
  const text = env[name]?.trim() ?? "";
  if (!text) return "empty";
  if (isPlaceholderModel(text, modelPrefixes)) return "placeholder";
  return present(text, name) ? "real" : "empty";
}

// Combine alternative env names for one category (e.g. the two Ollama
// Cloud key names, or compat tier models): a real value in any
// alternative makes the category real, and only an all-placeholder
// category blocks the provider.
function categoryState(env: Environment, names: readonly string[], modelPrefixes: readonly string[] = []): FieldState {
  let state: FieldState = "empty";
  for (const name of names) {
    const field = fieldState(env, name, modelPrefixes);
    if (field === "real") return "real";
    if (field === "placeholder") state = "placeholder";
  }
  return state;
}

interface ProviderState {
  /** An explicitly set base/model/key field is a placeholder. */
  blocked: boolean;
  base: boolean;
  model: boolean;
  key: boolean;
  any: boolean;
}

function providerState(
  env: Environment,
  baseNames: readonly string[],
  modelNames: readonly string[],
  modelPrefixes: readonly string[],
  keyNames: readonly string[] = [],
): ProviderState {
  const base = categoryState(env, baseNames);
  const model = categoryState(env, modelNames, modelPrefixes);
  const key = categoryState(env, keyNames);
  return {
    blocked: [base, model, key].includes("placeholder"),
    base: base === "real",
    model: model === "real",
    key: key === "real",
    any: [base, model, key].includes("real"),
  };
}

const COMPAT_MODEL_NAMES = ["OPENAI_COMPAT_GATEWAY_MODEL", "OPENAI_COMPAT_GATEWAY_MODEL_HIGH", "OPENAI_COMPAT_GATEWAY_MODEL_MID", "OPENAI_COMPAT_GATEWAY_MODEL_LOW"] as const;

function stripCustomOpenAIPrefix(model: string): string {
  let slug = model.trim();
  while (slug.toLowerCase().startsWith("custom/")) slug = slug.slice("custom/".length).trim();
  return slug;
}

function customOpenAIState(env: Environment) {
  const model = env.CUSTOM_OPENAI_MODEL?.trim() || "gpt-4o-mini";
  const slug = stripCustomOpenAIPrefix(model);
  const configured = has(env, "CUSTOM_OPENAI_API_BASE") && has(env, "CUSTOM_OPENAI_API_KEY")
    && !isPlaceholder(model) && !isPlaceholder(slug);
  return { configured, slug };
}

function customOpenAIModelId(env: Environment): string | null {
  const { configured, slug } = customOpenAIState(env);
  return configured ? `custom/${slug}` : null;
}

function dynamicModelIds(env: Environment): string[] {
  const result: string[] = [];
  const custom = customOpenAIModelId(env);
  if (custom) result.push(custom);
  const ollama = providerState(env, ["OLLAMA_API_BASE"], ["OLLAMA_MODEL"], ["ollama_chat/", "ollama/"]);
  if (!ollama.blocked && ollama.any) {
    const model = ollama.model ? env.OLLAMA_MODEL!.trim() : "llama3.2";
    if (!model.startsWith("ollama/")) result.push(model.startsWith("ollama_chat/") ? model : `ollama_chat/${model}`);
  }
  // These are the shortcuts actually collected by litellm_dynamic_config.py.
  // Other local endpoints need an explicit DECEPTICON_MODEL* or extra-model ID.
  const vllm = providerState(env, ["VLLM_API_BASE", "HOSTED_VLLM_API_BASE"], ["VLLM_MODEL", "HOSTED_VLLM_MODEL"], ["hosted_vllm/", "vllm/"]);
  const vllmModel = ["VLLM_MODEL", "HOSTED_VLLM_MODEL"].map((name) => env[name]?.trim()).find((model) => model && !isPlaceholderModel(model, ["hosted_vllm/", "vllm/"]));
  if (!vllm.blocked && vllm.base && vllmModel && !vllmModel.startsWith("vllm/")) result.push(vllmModel.startsWith("hosted_vllm/") ? vllmModel : `hosted_vllm/${vllmModel}`);
  if (has(env, "OPENAI_COMPAT_GATEWAY_API_BASE") && has(env, "OPENAI_COMPAT_GATEWAY_API_KEY")) {
    for (const name of COMPAT_MODEL_NAMES) {
      const model = env[name]?.trim();
      // Placeholder tier models are skipped; a real shared/tier model
      // still registers (mirrors the Rust compat fallback).
      if (model && !isPlaceholderModel(model, ["compat/"]) && !/\s/.test(model)) result.push(model.startsWith("compat/") ? model : `compat/${model}`);
    }
  }
  const extras = env.DECEPTICON_LITELLM_MODELS?.trim();
  if (extras) {
    let entries: unknown = extras.split(",");
    if (extras.startsWith("[")) { try { entries = JSON.parse(extras); } catch { /* invalid setting is not a selectable route */ } }
    if (Array.isArray(entries)) for (const entry of entries) if (typeof entry === "string" && entry.includes("/") && !isPlaceholderModelId(entry.trim())) result.push(entry.trim());
  }
  for (const [name, value] of Object.entries(env)) {
    if (name === "DECEPTICON_MODEL" || name === "DECEPTICON_MODEL_FALLBACK" ||
      (name.startsWith("DECEPTICON_MODEL_") && !/(PROFILE|PROVIDER|TEMPERATURE|MAX_TOKENS)$/.test(name))) {
      if (value?.includes("/") && !isPlaceholderModelId(value.trim())) result.push(value.trim());
    }
  }
  return result;
}

export function isConfiguredModel(id: string, env: Environment): boolean {
  if (isPlaceholderModelId(id)) return false;
  // OAuth: the flag is the intent signal (the credential file lives on
  // the host), but an explicitly placeholder env token is a template
  // leftover and rejects the method. An empty token stays neutral.
  const oauth = (flag: string, tokenNames: readonly string[]) =>
    has(env, flag) && categoryState(env, tokenNames) !== "placeholder";
  if (id.startsWith("auth/claude-")) return oauth("DECEPTICON_AUTH_CLAUDE_CODE", ["ANTHROPIC_OAUTH_TOKEN"]);
  if (id.startsWith("auth/gpt-")) return has(env, "DECEPTICON_AUTH_CHATGPT");
  for (const [prefix, flag, tokenNames] of [
    ["gemini-sub/", "DECEPTICON_AUTH_GEMINI", ["GEMINI_ACCESS_TOKEN", "GEMINI_SESSION_COOKIES"]],
    ["copilot/", "DECEPTICON_AUTH_COPILOT", ["COPILOT_ACCESS_TOKEN", "COPILOT_REFRESH_TOKEN"]],
    ["grok-sub/", "DECEPTICON_AUTH_GROK", ["GROK_ACCESS_TOKEN", "GROK_SESSION_TOKEN"]],
    ["pplx-sub/", "DECEPTICON_AUTH_PERPLEXITY", ["PERPLEXITY_ACCESS_TOKEN", "PERPLEXITY_SESSION_TOKEN"]],
  ] as const) if (id.startsWith(prefix)) return oauth(flag, tokenNames);
  if (id.startsWith("bedrock/")) return has(env, "AWS_PROFILE") || (has(env, "AWS_ACCESS_KEY_ID") && has(env, "AWS_SECRET_ACCESS_KEY"));
  // Companion fields for multi-field providers: a real key/credential
  // next to a missing or placeholder base/project is not configured.
  if (id.startsWith("vertex_ai/")) return has(env, "GOOGLE_APPLICATION_CREDENTIALS") && has(env, "VERTEXAI_PROJECT");
  if (id.startsWith("azure/")) return has(env, "AZURE_API_KEY") && has(env, "AZURE_API_BASE");
  if (id.startsWith("cfgateway/")) return has(env, "CLOUDFLARE_AI_GATEWAY_API_KEY") && has(env, "CLOUDFLARE_AI_GATEWAY_API_BASE");
  // Ollama Cloud ids are catalog routes, so they are judged directly
  // against the env (a placeholder base/model/key blocks them even when
  // the catalog route's key is present); the key requirement itself is
  // the pre-existing CLI behavior and is preserved.
  if (id.startsWith("ollama_cloud/")) {
    const cloud = providerState(env, ["OLLAMA_CLOUD_API_BASE"], ["OLLAMA_CLOUD_MODEL"], ["ollama_cloud/"], ["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"]);
    return !cloud.blocked && cloud.key;
  }
  if (dynamicModelIds(env).includes(id)) {
    // Local providers: an explicitly set placeholder base/model/key
    // blocks the provider even when another field is real; an empty
    // model keeps the default and an empty base keeps the default base.
    if (id.startsWith("custom/")) {
      return customOpenAIState(env).configured && !isPlaceholder(stripCustomOpenAIPrefix(id));
    }
    if (id.startsWith("compat/")) {
      const compat = providerState(env, ["OPENAI_COMPAT_GATEWAY_API_BASE"], COMPAT_MODEL_NAMES, ["compat/"], ["OPENAI_COMPAT_GATEWAY_API_KEY"]);
      return !compat.blocked && compat.base && compat.key;
    }
    if (id.startsWith("ollama_chat/")) {
      const ollama = providerState(env, ["OLLAMA_API_BASE"], ["OLLAMA_MODEL"], ["ollama_chat/", "ollama/"]);
      return !ollama.blocked && ollama.any;
    }
    if (id.startsWith("lm_studio/")) {
      const lmStudio = providerState(env, ["LMSTUDIO_API_BASE"], ["LMSTUDIO_MODEL"], ["lm_studio/"]);
      return !lmStudio.blocked && lmStudio.any;
    }
    if (id.startsWith("llamacpp/")) {
      const llamacpp = providerState(env, ["LLAMACPP_API_BASE"], ["LLAMACPP_MODEL"], ["llamacpp/"]);
      return !llamacpp.blocked && llamacpp.any;
    }
    if (id.startsWith("hosted_vllm/")) {
      const vllm = providerState(env, ["VLLM_API_BASE", "HOSTED_VLLM_API_BASE"], ["VLLM_MODEL", "HOSTED_VLLM_MODEL"], ["hosted_vllm/", "vllm/"]);
      return !vllm.blocked && vllm.base;
    }
    const provider = id.split("/", 1)[0];
    const required = Object.entries(CONFIGURED_MODEL_ROUTES).find(([route, names]) => route.startsWith(`${provider}/`) && names.length)?.[1];
    if (required) return required.every((name) => has(env, name));
  }
  const required = CONFIGURED_MODEL_ROUTES[id];
  return required !== undefined && required.length > 0 && required.every((name) => has(env, name));
}

export function configuredModelGroups(groups: Readonly<Record<string, readonly string[]>>, env: Environment): Record<string, string[]> {
  const result: Record<string, string[]> = {};
  const seen = new Set<string>();
  for (const [group, models] of Object.entries(groups)) {
    const available = models.filter((id) => !isPlaceholderModelId(id) && !seen.has(id) && isConfiguredModel(id, env));
    if (available.length) { result[group] = available; available.forEach((id) => seen.add(id)); }
  }
  const custom = dynamicModelIds(env).filter((id) => !seen.has(id) && isConfiguredModel(id, env));
  if (custom.length) result["Configured custom / local"] = [...new Set(custom)].sort();
  return result;
}
