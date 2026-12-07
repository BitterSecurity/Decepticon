import { afterEach, expect, test, vi } from "vitest";
import model from "./model.js";
import { getModelOverride, setModelOverride } from "./modelOverride.js";
import type { CommandContext } from "./types.js";

afterEach(() => { setModelOverride(""); vi.unstubAllEnvs(); vi.unstubAllGlobals(); });

test("a registered Ollama model can be selected without a catalogue warning", async () => {
  vi.stubEnv("DECEPTICON_COMPOSE_ENV_FILE", "/nonexistent/decepticon-test.env");
  vi.stubEnv("LITELLM_MASTER_KEY", "fixture-master-key");
  vi.stubEnv("OLLAMA_API_BASE", "http://localhost:11434");
  vi.stubEnv("OLLAMA_MODEL", "qwen3-coder:30b");
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ data: [{ id: "ollama_chat/qwen3-coder:30b" }] }), { status: 200 })));
  const messages: string[] = [];
  const context: CommandContext = {
    addSystemEvent: text => messages.push(text), clearEvents() {}, submit() {}, resume() {}, exit() {},
  };
  await model.execute("", context);
  expect(messages[0]).toContain("ollama_chat/qwen3-coder:30b");
  await model.execute("ollama_chat/qwen3-coder:30b", context);
  expect(getModelOverride()).toBe("ollama_chat/qwen3-coder:30b");
  expect(messages.some(text => text.includes("not in the built-in catalog"))).toBe(false);
});
