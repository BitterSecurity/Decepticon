import { afterEach, expect, it, vi } from "vitest";
import model from "./model.js";
import { getModelOverride, setModelOverride } from "./modelOverride.js";
import type { ChoicePickerRequest, CommandContext } from "./types.js";

afterEach(() => { setModelOverride(""); vi.unstubAllEnvs(); });

function run(args: string): { events: string[]; picker?: ChoicePickerRequest } {
  const result: { events: string[]; picker?: ChoicePickerRequest } = { events: [] };
  const ctx: CommandContext = {
    addSystemEvent: (text) => result.events.push(text), clearEvents() {}, submit() {}, resume() {}, exit() {},
    openPicker: (request) => { result.picker = request; },
  };
  model.execute(args, ctx);
  return result;
}

it("does not show the whole catalogue without configured providers", () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  const picker = run("").picker;
  expect(picker?.options).toEqual([{ label: "Default credential chain", value: "clear" }]);
});

it("offers only the configured provider in the picker and completion", () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("ANTHROPIC_API_KEY", `sk-ant-${"a".repeat(40)}`);
  const choices = run("").picker?.options.map((option) => option.value) ?? [];
  expect(choices).toContain("anthropic/claude-sonnet-4-6");
  expect(choices).not.toContain("openai/gpt-5.5");
  expect(model.complete?.("anthropic/claude-sonnet")).toContain("anthropic/claude-sonnet-4-6");
  expect(model.complete?.("openai/")).toEqual([]);
});

it("rejects unconfigured IDs without replacing the active model", () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("OPENAI_API_KEY", "");
  vi.stubEnv("DECEPTICON_AUTH_CLAUDE_CODE", "true");
  setModelOverride("openai/gpt-5.4");
  for (const id of ["unknown/not-registered", "custom/new-model", "openai/gpt-5.5", "auth/claude-not-registered"]) {
    expect(run(id).events.at(-1)).toContain("no configured route");
    expect(getModelOverride()).toBe("openai/gpt-5.4");
  }
});

it("keeps explicitly configured dynamic IDs and clear available", () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("DECEPTICON_LITELLM_MODELS", "custom/new-model");
  vi.stubEnv("CUSTOM_OPENAI_API_BASE", "http://localhost:8000/v1");
  vi.stubEnv("CUSTOM_OPENAI_API_KEY", "x".repeat(24));
  const events = run("custom/new-model").events;
  expect(events.at(-1)).toContain("Model override set: custom/new-model");
  expect(getModelOverride()).toBe("custom/new-model");
  run("clear");
  expect(getModelOverride()).toBe("");
});
