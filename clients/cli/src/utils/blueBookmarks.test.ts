import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, renameSync, rmSync, statSync, symlinkSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { blueBookmarkScope, readBlueBookmarks, setBlueBookmark } from "./blueBookmarks.js";

let root: string;
beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "blue-bookmarks-test-"));
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "incident-review");
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", join(root, "workspace-a"));
  vi.stubEnv("DECEPTICON_BLUE_WORKSPACE", "");
});
afterEach(() => {
  vi.unstubAllEnvs();
  rmSync(root, { recursive: true, force: true });
});

function firstSnapshot(directory: string): string {
  return join(directory, readdirSync(directory).sort()[0]);
}

it.skipIf(process.platform === "win32")("saves only private IDs, persists across reopen, and removes without affecting other IDs", () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-a", true);
  if (process.platform !== "win32") expect(statSync(firstSnapshot(scope.path)).mode & 0o777).toBe(0o600);
  setBlueBookmark(scope, "incident-b", true);
  setBlueBookmark(scope, "incident-a", true);
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual(["incident-a", "incident-b"]);
  setBlueBookmark(scope, "incident-a", false);
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual(["incident-b"]);
});

it.skipIf(process.platform === "win32")("isolates same-name workspaces and refuses a valid bookmark file copied across them", () => {
  const first = blueBookmarkScope()!;
  setBlueBookmark(first, "incident-a", true);
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", join(root, "workspace-b"));
  const second = blueBookmarkScope()!;
  expect([...readBlueBookmarks(second)]).toEqual([]);
  setBlueBookmark(second, "incident-b", true);
  expect([...readBlueBookmarks(first)]).toEqual(["incident-a"]);
  const source = firstSnapshot(first.path);
  const target = firstSnapshot(second.path);
  copyFileSync(source, target);
  expect(() => readBlueBookmarks(second)).toThrow("belongs to another workspace");
  expect(() => setBlueBookmark(second, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(target, "utf8")).toBe(readFileSync(source, "utf8"));
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "different-engagement");
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual([]);
});

it.skipIf(process.platform === "win32")("never reads linked or nonprivate bookmark files", () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-a", true);
  const snapshot = firstSnapshot(scope.path);
  const original = readFileSync(snapshot, "utf8");
  const other = join(root, "foreign.json");
  writeFileSync(other, original, { mode: 0o600 });
  rmSync(snapshot);
  symlinkSync(other, snapshot);
  expect(() => readBlueBookmarks(scope)).toThrow("unsafe");
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(other, "utf8")).toBe(original);
  rmSync(snapshot);
  symlinkSync(join(root, "missing.json"), snapshot);
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("unsafe");
  unlinkSync(snapshot);
  linkSync(other, snapshot);
  expect(() => readBlueBookmarks(scope)).toThrow("unsafe");
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(other, "utf8")).toBe(original);
  rmSync(snapshot);
  writeFileSync(snapshot, original);
  chmodSync(snapshot, 0o644);
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("unsafe");
  chmodSync(snapshot, 0o600);
  chmodSync(dirname(scope.path), 0o755);
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("unsafe");
});

it.skipIf(process.platform === "win32").each(["{invalid json", JSON.stringify({ version: 1, revision: 1, scope: "unknown", ids: "incident-a" }), "x".repeat(33_000)])(
  "does not silently reset a malformed bookmark file (%#)", (contents) => {
    const scope = blueBookmarkScope()!;
    setBlueBookmark(scope, "incident-a", true);
    const snapshot = firstSnapshot(scope.path);
    writeFileSync(snapshot, contents);
    expect(() => readBlueBookmarks(scope)).toThrow("Blue bookmark file is damaged");
    expect(() => setBlueBookmark(scope, "incident-a", false)).toThrow("it was not changed");
    expect(readFileSync(snapshot, "utf8")).toBe(contents);
  });

function expectPrivacyRefusal(): void {
  const scope = blueBookmarkScope()!;
  expect(() => readBlueBookmarks(scope)).toThrow("private ownership cannot be verified");
  expect(() => setBlueBookmark(scope, "incident-a", true)).toThrow("private ownership cannot be verified");
  expect(() => setBlueBookmark(scope, "incident-a", false)).toThrow("private ownership cannot be verified");
  expect(existsSync(scope.path)).toBe(false);

  mkdirSync(scope.path, { recursive: true });
  const existing = join(scope.path, "0000000000000001.json");
  writeFileSync(existing, "existing private data");
  expect(() => readBlueBookmarks(scope)).toThrow("private ownership cannot be verified");
  expect(() => setBlueBookmark(scope, "incident-a", true)).toThrow("private ownership cannot be verified");
  expect(() => setBlueBookmark(scope, "incident-a", false)).toThrow("private ownership cannot be verified");
  expect(readFileSync(existing, "utf8")).toBe("existing private data");
  expect(readdirSync(scope.path)).toEqual(["0000000000000001.json"]);
}

it("refuses persistent operations under the Windows policy", () => {
  const descriptor = Object.getOwnPropertyDescriptor(process, "platform")!;
  try {
    Object.defineProperty(process, "platform", { ...descriptor, value: "win32" });
    expectPrivacyRefusal();
  } finally {
    Object.defineProperty(process, "platform", descriptor);
  }
});

it.skipIf(process.platform !== "win32")("refuses persistent operations on native Windows", () => {
  expectPrivacyRefusal();
});

it.skipIf(process.platform === "win32")("refuses persistent operations when the owner cannot be determined", () => {
  vi.stubGlobal("process", new Proxy(process, {
    get(target, key, receiver) {
      return key === "getuid" ? undefined : Reflect.get(target, key, receiver);
    },
  }));
  try { expectPrivacyRefusal(); }
  finally { vi.unstubAllGlobals(); }
});

const pausedWriter = `
import fs from "node:fs";
import { registerHooks, syncBuiltinESMExports } from "node:module";
import ts from "typescript";
registerHooks({
  resolve(specifier, context, nextResolve) {
    return nextResolve(specifier === "./runtimeWorkspace.js" ? "./runtimeWorkspace.ts" : specifier, context);
  },
  load(url, context, nextLoad) {
    if (!url.startsWith("file:") || !url.endsWith(".ts")) return nextLoad(url, context);
    const { outputText } = ts.transpileModule(fs.readFileSync(new URL(url), "utf8"), {
      compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
    });
    return { format: "module", shortCircuit: true, source: outputText };
  },
});
const publish = fs.linkSync;
fs.linkSync = (source, destination) => {
  const pauseAfterLink = process.argv[3] === "after";
  if (pauseAfterLink) publish(source, destination);
  fs.writeSync(1, JSON.stringify(destination) + "\\n");
  fs.readSync(0, Buffer.alloc(1), 0, 1, null);
  if (!pauseAfterLink) publish(source, destination);
};
syncBuiltinESMExports();
// Load the real writer only after installing the filesystem barrier.
const { blueBookmarkScope, setBlueBookmark } = await import(process.argv[1]);
try {
  setBlueBookmark(blueBookmarkScope(), process.argv[2], true);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
`;

function pausePublication(id: string, when: "before" | "after" = "before") {
  const module = new URL("./blueBookmarks.ts", import.meta.url).href;
  const child = spawn(process.execPath, ["--input-type=module", "-e", pausedWriter, module, id, when], { stdio: ["pipe", "pipe", "pipe"] });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (chunk) => { stderr += chunk; });
  const { promise: result, resolve, reject } = Promise.withResolvers<{ code: number | null; stderr: string }>();
  child.once("error", reject);
  child.once("close", (code) => resolve({ code, stderr }));
  return {
    result,
    async destination(): Promise<string> {
      const line = await lines.next();
      if (line.done) throw new Error(`Bookmark writer exited before publication: ${(await result).stderr}`);
      return JSON.parse(line.value);
    },
    release: () => child.stdin.end("x"),
    stop: () => child.kill(),
  };
}

it.skipIf(process.platform === "win32")("does not replace a linked entry moved into the destination after validation", async () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-a", true);
  const previous = firstSnapshot(scope.path);
  const original = readFileSync(previous, "utf8");
  const writer = pausePublication("incident-b");
  try {
    const destination = await writer.destination();
    const foreign = join(root, "foreign.json");
    writeFileSync(foreign, "foreign bookmark state", { mode: 0o644 });
    const replacement = join(root, "replacement");
    symlinkSync(foreign, replacement);
    renameSync(replacement, destination);
    writer.release();
    expect(await writer.result).toEqual({ code: 1, stderr: expect.stringContaining("this update was not applied") });
    expect(readlinkSync(destination)).toBe(foreign);
    expect(readFileSync(foreign, "utf8")).toBe("foreign bookmark state");
    expect(readFileSync(previous, "utf8")).toBe(original);
    expect(() => readBlueBookmarks(scope)).toThrow("unsafe");
  } finally {
    writer.stop();
  }
});

it.skipIf(process.platform === "win32")("reopens a published bookmark if the writer exits before removing its staging name", async () => {
  const scope = blueBookmarkScope()!;
  const writer = pausePublication("incident-a", "after");
  try {
    const published = await writer.destination();
    expect(statSync(published).nlink).toBe(2);
    expect([...readBlueBookmarks(scope)]).toEqual(["incident-a"]);
    writer.stop();
    await writer.result;
    expect(statSync(published).nlink).toBe(2);
    setBlueBookmark(scope, "incident-b", true);
    expect([...readBlueBookmarks(scope)]).toEqual(["incident-a", "incident-b"]);
  } finally {
    writer.stop();
  }
});

it.skipIf(process.platform === "win32")("reports a concurrent distinct add as a conflict and preserves both adds after retry", async () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-original", true);
  const first = pausePublication("incident-a");
  const second = pausePublication("incident-b");
  try {
    await Promise.all([first.destination(), second.destination()]);
    first.release();
    second.release();
    const results = await Promise.all([first.result, second.result]);
    expect(results.map(({ code }) => code).sort()).toEqual([0, 1]);
    const losingIndex = results.findIndex(({ code }) => code === 1);
    expect(results[losingIndex].stderr).toContain("this update was not applied");
    const distinct = ["incident-a", "incident-b"];
    expect([...readBlueBookmarks(scope)]).toEqual(["incident-original", distinct[1 - losingIndex]]);
    setBlueBookmark(scope, distinct[losingIndex], true);
    expect([...readBlueBookmarks(scope)].sort()).toEqual(["incident-a", "incident-b", "incident-original"]);
  } finally {
    first.stop();
    second.stop();
  }
});
