import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { composerPath, loadComposer, openComposer, saveComposer } from "./composerStorage.js";

let home: string;
beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), "composer-storage-"));
  vi.stubEnv("DECEPTICON_HOME", home);
  vi.stubEnv("DECEPTICON_STATE_DIR", undefined);
  vi.stubEnv("DECEPTICON_API_URL", undefined);
});

afterEach(() => {
  vi.unstubAllEnvs();
  rmSync(home, { recursive: true, force: true });
});

it("reads an existing default-server draft without rewriting its file", () => {
  // Pin the original filename independently of the current path implementation.
  const path = join(home, "composer", "a53b9cd2b06058c851378e9aa32841666d2ef06345002feb4ac0ea7fa740b56f.json");
  const stored = '{"history":["이전"],"draft":"미전송"}\n';
  mkdirSync(dirname(path));
  writeFileSync(path, stored);
  expect(composerPath("fixture")).toBe(path);
  expect(loadComposer(path)).toEqual({ draft: "미전송", history: ["이전"] });
  expect(readFileSync(path, "utf8")).toBe(stored);
});

it("isolates drafts by server and engagement under the selected state directory", () => {
  const state = join(home, "state");
  vi.stubEnv("DECEPTICON_STATE_DIR", state);
  const path = composerPath("fixture");
  expect(dirname(path)).toBe(join(state, "composer"));
  saveComposer(path, { draft: "local", history: [] });
  expect(loadComposer(composerPath("other"))).toEqual({ draft: "", history: [] });
  vi.stubEnv("DECEPTICON_API_URL", "https://other.invalid");
  expect(loadComposer(composerPath("fixture"))).toEqual({ draft: "", history: [] });
});

it.skipIf(process.platform === "win32")("keeps new and replaced drafts private on POSIX", () => {
  const path = composerPath("fixture");
  for (const draft of ["first", "second"]) {
    saveComposer(path, { draft, history: [] });
    expect(statSync(dirname(path)).mode & 0o077).toBe(0);
    expect(statSync(path).mode & 0o077).toBe(0);
    expect(readdirSync(dirname(path))).toEqual([basename(path)]);
    expect(loadComposer(path).draft).toBe(draft);
  }
});

it.each([
  ["truncated JSON", '{"draft":', SyntaxError],
  ["invalid draft", '{"draft":1,"history":[]}', TypeError],
  ["mixed history", '{"draft":"text","history":["first",2]}', TypeError],
] as const)("rejects %s without discarding the existing bytes", (_, stored, error) => {
  const path = join(home, "invalid.json");
  writeFileSync(path, stored);
  expect(() => loadComposer(path)).toThrow(error);
  expect(readFileSync(path, "utf8")).toBe(stored);
});

it("rejects invalid UTF-8 instead of silently replacing original draft bytes", () => {
  const path = join(home, "invalid-encoding.json");
  const stored = Buffer.concat([Buffer.from('{"draft":"'), Buffer.from([0xff]), Buffer.from('","history":[]}')]);
  writeFileSync(path, stored);
  expect(() => loadComposer(path)).toThrow(TypeError);
  expect(readFileSync(path)).toEqual(stored);
});

it("tracks successive saves and does not recreate an externally deleted draft", () => {
  const path = composerPath("deleted");
  const file = openComposer(path);
  file.save({ draft: "initial", history: [] });
  file.save({ draft: "latest", history: ["prior"] });
  expect(loadComposer(path)).toEqual({ draft: "latest", history: ["prior"] });
  rmSync(path);
  expect(() => file.save({ draft: "stale", history: [] })).toThrow("changed");
  expect(readdirSync(dirname(path))).toEqual([]);
});

it("preserves a file that became unreadable after opening", () => {
  const path = composerPath("damaged");
  saveComposer(path, { draft: "valid", history: [] });
  const file = openComposer(path);
  const damaged = Buffer.from([0xff]);
  writeFileSync(path, damaged);
  expect(() => file.save({ draft: "pending", history: [] })).toThrow("changed");
  expect(readFileSync(path)).toEqual(damaged);
});

it("keeps an interrupted save from a previous process with the same PID", () => {
  const path = composerPath("interrupted");
  mkdirSync(dirname(path));
  const previous = `${path}.${process.pid}.tmp`;
  writeFileSync(previous, "previous bytes");
  saveComposer(path, { draft: "current", history: [] });
  expect(loadComposer(path).draft).toBe("current");
  expect(readFileSync(previous, "utf8")).toBe("previous bytes");
  expect(readdirSync(dirname(path)).sort()).toEqual([basename(path), basename(previous)]);
});

it("removes only the current staging file when publishing fails", () => {
  const path = composerPath("failed");
  mkdirSync(path, { recursive: true });
  const existing = join(path, "keep");
  writeFileSync(existing, "original");
  expect(() => saveComposer(path, { draft: "pending", history: [] })).toThrow();
  expect(readFileSync(existing, "utf8")).toBe("original");
  expect(readdirSync(dirname(path))).toEqual([basename(path)]);
});
