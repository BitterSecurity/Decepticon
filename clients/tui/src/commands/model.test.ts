import { afterEach, beforeEach, expect, it, vi } from "vitest";
import model from "./model.js";
import { getModelOverride, setModelOverride } from "./modelOverride.js";
import type { ChoicePickerRequest, CommandContext } from "./types.js";

beforeEach(() => { vi.stubEnv("LITELLM_MASTER_KEY", "fixture-master-key"); });
afterEach(() => { setModelOverride(""); vi.unstubAllEnvs(); vi.unstubAllGlobals(); });

function inventory(...ids: string[]): Response {
  return new Response(JSON.stringify({ data: ids.map((id) => ({ id })) }), { status: 200 });
}

function stubInventory(...ids: string[]): void {
  vi.stubGlobal("fetch", vi.fn(async () => inventory(...ids)));
}

async function run(args: string): Promise<{ events: string[]; picker?: ChoicePickerRequest }> {
  const result: { events: string[]; picker?: ChoicePickerRequest } = { events: [] };
  const ctx: CommandContext = {
    addSystemEvent: (text) => result.events.push(text), clearEvents() {}, submit() {}, resume() {}, exit() {},
    openPicker: (request) => { result.picker = request; },
  };
  await model.execute(args, ctx);
  return result;
}

it("does not show the whole catalogue without configured providers", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  stubInventory();
  const result = await run("");
  const picker = result.picker;
  expect(picker?.options).toEqual([{ label: "Default credential chain", value: "clear" }]);
  expect(result.events).toHaveLength(1);
  expect(result.events[0]).toContain("at least one model API key");
  expect(result.events[0]).toContain("actually loaded");
});

it("distinguishes configured routes missing from the proxy from missing credentials", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("ANTHROPIC_API_KEY", `sk-ant-${"a".repeat(40)}`);
  stubInventory();
  const result = await run("");
  expect(result.picker?.options).toEqual([{ label: "Default credential chain", value: "clear" }]);
  expect(result.events[0]).toContain("not registered by LiteLLM");
  expect(result.events[0]).not.toContain("at least one model API key");
});

it("offers only registered configured routes in the picker", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("ANTHROPIC_API_KEY", `sk-ant-${"a".repeat(40)}`);
  stubInventory("anthropic/claude-sonnet-4-6");
  const choices = (await run("")).picker?.options.map((option) => option.value) ?? [];
  expect(choices).toContain("anthropic/claude-sonnet-4-6");
  expect(choices).not.toContain("anthropic/claude-opus-4-7");
  expect(choices).not.toContain("openai/gpt-5.5");
  expect(model.complete?.("anthropic/claude-sonnet")).toContain("anthropic/claude-sonnet-4-6");
  expect(model.complete?.("openai/")).toEqual([]);
});

function configureCustomOpenAI(base: string, key: string, name: string): void {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_LITELLM_MODELS", "");
  vi.stubEnv("DECEPTICON_MODEL", "");
  vi.stubEnv("CUSTOM_OPENAI_API_BASE", base);
  vi.stubEnv("CUSTOM_OPENAI_API_KEY", key);
  vi.stubEnv("CUSTOM_OPENAI_MODEL", name);
}

it.each([
  ["unsloth/Qwen4-35B-A3B-GGUF", "custom/unsloth/Qwen4-35B-A3B-GGUF"],
  ["", "custom/gpt-4o-mini"],
  ["custom/qwen3-coder", "custom/qwen3-coder"],
])("resolves CUSTOM_OPENAI_MODEL=%j to %s with a short key", async (name, route) => {
  configureCustomOpenAI("http://localhost:9000/v1", "sk-local", name);
  stubInventory(route);

  expect((await run("")).picker?.options).toContainEqual({ label: route, value: route });
  expect(model.complete?.("custom/")).toEqual([route]);
  expect((await run(route)).events.at(-1)).toContain(`Model override set: ${route}`);
  expect(getModelOverride()).toBe(route);
});

it.each([
  { failure: "network", message: "network or timeout error" },
  { failure: 401, message: "HTTP 401" },
  { failure: 500, message: "HTTP 500" },
  { failure: "empty", message: "not registered" },
])("keeps custom endpoint and credentials private on $failure discovery", async ({ failure, message }) => {
  const base = "https://ops:super-secret-pass@private-gpu-10-42.internal:8443/v1";
  const key = "sk-short-secret-99";
  const master = "sk-master-secret-9999999999999999";
  const name = "unsloth/Qwen4-35B-A3B-GGUF";
  configureCustomOpenAI(base, key, name);
  vi.stubEnv("LITELLM_MASTER_KEY", master);
  vi.stubEnv("DECEPTICON_LITELLM_URL", "http://127.0.0.1:9400");
  vi.stubGlobal("fetch", vi.fn(async () => {
    if (failure === "network") throw new Error("connect ECONNREFUSED 10.42.0.99:8443");
    if (typeof failure === "number") return new Response(`${base} ${key} ${master}`, { status: failure });
    return inventory();
  }));
  setModelOverride("openai/gpt-5.4");

  const list = await run("");
  const direct = await run(`custom/${name}`);
  expect(fetch).toHaveBeenCalledTimes(2);
  for (const call of [1, 2]) {
    expect(fetch).toHaveBeenNthCalledWith(call, "http://127.0.0.1:9400/v1/models", expect.any(Object));
  }
  expect(list.events.at(-1)).toContain(message);
  expect(direct.events.at(-1)).toContain(message);
  expect(getModelOverride()).toBe("openai/gpt-5.4");
  if (failure === "empty") {
    expect(list.picker?.options).toEqual([{ label: "Default credential chain", value: "clear" }]);
  } else {
    expect(list.picker).toBeUndefined();
  }
  const output = JSON.stringify({ list, direct, completions: model.complete?.("") });
  for (const secret of ["private-gpu-10-42.internal", "super-secret-pass", "ops:", "10.42.0.99", "8443", key, master]) {
    expect(output).not.toContain(secret);
  }
});

it("rejects unconfigured IDs without replacing the active model", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("OPENAI_API_KEY", "");
  vi.stubEnv("DECEPTICON_AUTH_CLAUDE_CODE", "true");
  setModelOverride("openai/gpt-5.4");
  for (const id of ["unknown/not-registered", "custom/new-model", "openai/gpt-5.5", "auth/claude-not-registered"]) {
    expect((await run(id)).events.at(-1)).toContain("no configured route");
    expect(getModelOverride()).toBe("openai/gpt-5.4");
  }
});

it("keeps explicitly configured dynamic IDs and clear available", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_LITELLM_MODELS", "custom/new-model");
  vi.stubEnv("CUSTOM_OPENAI_API_BASE", "http://localhost:8000/v1");
  vi.stubEnv("CUSTOM_OPENAI_API_KEY", "x".repeat(24));
  stubInventory("custom/new-model");
  const events = (await run("custom/new-model")).events;
  expect(events.at(-1)).toContain("Model override set: custom/new-model");
  expect(getModelOverride()).toBe("custom/new-model");
  await run("clear");
  expect(getModelOverride()).toBe("");
});

it("rejects a locally configured model absent from the live proxy", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  stubInventory("auth/gpt-6-astra");
  setModelOverride("auth/gpt-6-astra");
  const result = await run("auth/gpt-6.1-sol");
  expect(result.events.at(-1)).toContain("not registered on the LiteLLM proxy");
  expect(getModelOverride()).toBe("auth/gpt-6-astra");
});

it("keeps the active model when the proxy cannot return its inventory", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubGlobal("fetch", vi.fn(async () => new Response("unavailable", { status: 503 })));
  setModelOverride("auth/gpt-6-astra");
  const result = await run("auth/gpt-6.1-sol");
  expect(result.events.at(-1)).toContain("HTTP 503");
  expect(getModelOverride()).toBe("auth/gpt-6-astra");
});

it("does not contact LiteLLM or change the override when the master key is missing", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubEnv("LITELLM_MASTER_KEY", "   ");
  const fetchMock = vi.fn();
  vi.stubGlobal("fetch", fetchMock);
  setModelOverride("auth/gpt-6-astra");
  for (const arg of ["", "auth/gpt-6.1-sol"]) {
    const result = await run(arg);
    expect(result.events.at(-1)).toContain("LITELLM_MASTER_KEY is required for LiteLLM route lookup");
    expect(result.events.at(-1)).toContain("Current model is unchanged");
    expect(result.picker).toBeUndefined();
    expect(getModelOverride()).toBe("auth/gpt-6-astra");
  }
  expect(fetchMock).not.toHaveBeenCalled();
});

it("rejects an invalid proxy inventory without changing the model", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ models: ["auth/gpt-6.1-sol"] }), { status: 200 })));
  setModelOverride("auth/gpt-6-astra");
  const result = await run("auth/gpt-6.1-sol");
  expect(result.events.at(-1)).toContain("invalid model list");
  expect(getModelOverride()).toBe("auth/gpt-6-astra");
});

it("does not print a network error that might contain credentials", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubGlobal("fetch", vi.fn(async () => { throw new Error("secret-test-key"); }));
  const result = await run("auth/gpt-6-astra");
  expect(result.events.at(-1)).toContain("network or timeout error");
  expect(result.events.join("\n")).not.toContain("secret-test-key");
  expect(getModelOverride()).toBe("");
});

it("uses the configured proxy URL and master key for the registered route lookup", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubEnv("DECEPTICON_LITELLM_URL", "http://127.0.0.1:9400");
  vi.stubEnv("LITELLM_MASTER_KEY", "fixture-master-key");
  stubInventory("auth/gpt-6-astra");
  await run("auth/gpt-6-astra");
  expect(fetch).toHaveBeenCalledWith("http://127.0.0.1:9400/v1/models", expect.objectContaining({
    headers: { Authorization: "Bearer fixture-master-key" },
    signal: expect.any(AbortSignal),
  }));
  expect(getModelOverride()).toBe("auth/gpt-6-astra");
});

it("uses the host LiteLLM port when the CLI runs outside Compose", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  vi.stubEnv("DECEPTICON_LITELLM_URL", "");
  vi.stubEnv("DECEPTICON_LLM__PROXY_URL", "");
  vi.stubEnv("LITELLM_PORT", "4400");
  stubInventory("auth/gpt-6-astra");
  await run("auth/gpt-6-astra");
  expect(fetch).toHaveBeenCalledWith("http://127.0.0.1:4400/v1/models", expect.any(Object));
});

it("does not restore a stale selection after clear", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  let resolve!: (response: Response) => void;
  vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((done) => { resolve = done; })));
  const pending = run("auth/gpt-6-astra");
  await run("clear");
  resolve(inventory("auth/gpt-6-astra"));
  await pending;
  expect(getModelOverride()).toBe("");
});

it("does not apply a slower selection over a newer one", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_AUTH_CHATGPT", "true");
  const responses: Array<(response: Response) => void> = [];
  vi.stubGlobal("fetch", vi.fn(() => new Promise<Response>((done) => { responses.push(done); })));
  const first = run("auth/gpt-6-astra");
  const second = run("auth/gpt-6.1-sol");
  responses[1]!(inventory("auth/gpt-6.1-sol"));
  await second;
  responses[0]!(inventory("auth/gpt-6-astra"));
  await first;
  expect(getModelOverride()).toBe("auth/gpt-6.1-sol");
});
