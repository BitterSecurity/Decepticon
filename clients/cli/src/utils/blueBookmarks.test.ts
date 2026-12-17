import { chmodSync, copyFileSync, linkSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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

it("saves only private IDs, persists across reopen, and removes without affecting other IDs", () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-a", true);
  setBlueBookmark(scope, "incident-b", true);
  setBlueBookmark(scope, "incident-a", true);
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual(["incident-a", "incident-b"]);
  if (process.platform !== "win32") expect(statSync(scope.path).mode & 0o777).toBe(0o600);
  setBlueBookmark(scope, "incident-a", false);
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual(["incident-b"]);
});

it("isolates same-name workspaces and refuses a valid bookmark file copied across them", () => {
  const first = blueBookmarkScope()!;
  setBlueBookmark(first, "incident-a", true);
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", join(root, "workspace-b"));
  const second = blueBookmarkScope()!;
  expect([...readBlueBookmarks(second)]).toEqual([]);
  setBlueBookmark(second, "incident-b", true);
  expect([...readBlueBookmarks(first)]).toEqual(["incident-a"]);
  copyFileSync(first.path, second.path);
  expect(() => readBlueBookmarks(second)).toThrow("belongs to another workspace");
  expect(() => setBlueBookmark(second, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(second.path, "utf8")).toBe(readFileSync(first.path, "utf8"));
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "different-engagement");
  expect([...readBlueBookmarks(blueBookmarkScope()!)]).toEqual([]);
});

it.skipIf(process.platform === "win32")("never reads linked or nonprivate bookmark files", () => {
  const scope = blueBookmarkScope()!;
  setBlueBookmark(scope, "incident-a", true);
  const original = readFileSync(scope.path, "utf8");
  const other = join(root, "foreign.json");
  writeFileSync(other, original, { mode: 0o600 });
  rmSync(scope.path);
  symlinkSync(other, scope.path);
  expect(() => readBlueBookmarks(scope)).toThrow("unsafe");
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(other, "utf8")).toBe(original);
  rmSync(scope.path);
  symlinkSync(join(root, "missing.json"), scope.path);
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("unsafe");
  rmSync(scope.path);
  linkSync(other, scope.path);
  expect(() => readBlueBookmarks(scope)).toThrow("unsafe");
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("it was not changed");
  expect(readFileSync(other, "utf8")).toBe(original);
  rmSync(scope.path);
  chmodSync(dirname(scope.path), 0o755);
  expect(() => setBlueBookmark(scope, "incident-b", true)).toThrow("unsafe");
});

it.each(["{invalid json", JSON.stringify({ version: 1, scope: "unknown", ids: "incident-a" }), "x".repeat(33_000)])(
  "does not silently reset a malformed bookmark file (%#)", (contents) => {
    const scope = blueBookmarkScope()!;
    setBlueBookmark(scope, "incident-a", true);
    writeFileSync(scope.path, contents);
    expect(() => readBlueBookmarks(scope)).toThrow("Blue bookmark file is damaged");
    expect(() => setBlueBookmark(scope, "incident-a", false)).toThrow("it was not changed");
    expect(readFileSync(scope.path, "utf8")).toBe(contents);
  });
