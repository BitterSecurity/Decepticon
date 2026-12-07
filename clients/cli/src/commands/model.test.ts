import { afterEach, expect, it, vi } from "vitest";
import model from "./model.js";
import { getModelOverride, setModelOverride } from "./modelOverride.js";
import type { ChoicePickerRequest, CommandContext } from "./types.js";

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
  const picker = (await run("")).picker;
  expect(picker?.options).toEqual([{ label: "Default credential chain", value: "clear" }]);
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
