// @vitest-environment jsdom
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useComposer } from "./useComposer.js";
import { composerPath, loadComposer } from "../state/composerStorage.js";

const roots: string[] = [];
afterEach(() => { cleanup(); vi.unstubAllEnvs(); for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });

it("does not restore a submitted command when opening its picker unmounts the composer", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-lifecycle-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const { result, unmount } = renderHook(() => useComposer("picker-test"));
  act(() => result.current.replace("/mode"));
  act(() => { result.current.remember("/mode"); unmount(); });
  expect(loadComposer(composerPath("picker-test"))).toEqual({ draft: "", history: ["/mode"] });
});

it("preserves the latest unsent draft when unmounted before React commits the edit", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-draft-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const { result, unmount } = renderHook(() => useComposer("draft-test"));
  act(() => { result.current.replace("보존할 초안"); unmount(); });
  expect(loadComposer(composerPath("draft-test")).draft).toBe("보존할 초안");
});

it("applies rapid edits to the latest draft and cursor before React renders", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-rapid-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const { result } = renderHook(() => useComposer("rapid-test"));
  act(() => {
    const editor = result.current;
    editor.replace("abc");
    editor.setCursor(2);
    const { value, cursor } = editor.snapshot();
    editor.replace(value.slice(0, cursor) + value.slice(cursor + 1));
    editor.setCursor(cursor);
  });
  expect(result.current.value).toBe("ab");
  expect(result.current.cursor).toBe(2);
});

it("preserves an unreadable draft across autosave and unmount", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-unreadable-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const path = composerPath("saved");
  const original = '{"draft":"미전송"';
  mkdirSync(dirname(path));
  writeFileSync(path, original);
  vi.useFakeTimers();
  try {
    const { result, unmount } = renderHook(() => useComposer("saved"));
    expect(result.current.error).toContain("saving is paused");
    expect(result.current.error).not.toContain("미전송");
    act(() => result.current.setError("Editor closed"));
    expect(result.current.error).toContain("Editor closed");
    expect(result.current.error).toContain("saving is paused");
    act(() => result.current.replace("edited"));
    act(() => vi.advanceTimersByTime(500));
    expect(readFileSync(path, "utf8")).toBe(original);
    unmount();
  } finally {
    vi.useRealTimers();
  }
  expect(readFileSync(path, "utf8")).toBe(original);
});

it("resumes draft saving when changing from unreadable to readable storage", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-switch-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const path = composerPath("broken");
  mkdirSync(dirname(path));
  writeFileSync(path, "invalid");
  const { result, rerender, unmount } = renderHook((key: string) => useComposer(key), {
    initialProps: "broken",
  });
  expect(result.current.error).toContain("saving is paused");
  rerender("healthy");
  expect(result.current.error).toBe("");
  act(() => result.current.replace("saved separately"));
  unmount();
  expect(loadComposer(composerPath("healthy")).draft).toBe("saved separately");
  expect(readFileSync(path, "utf8")).toBe("invalid");
});

it("keeps a changed draft when an older editor autosaves and closes", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-conflict-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const path = composerPath("conflict");
  const stored = '{"history":["earlier"],"draft":"다른 초안"}\n';
  vi.useFakeTimers();
  const output = vi.spyOn(process.stderr, "write").mockImplementation(() => true);
  try {
    const { result, unmount } = renderHook(() => useComposer("conflict"));
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, stored);
    act(() => result.current.replace("unsaved edit"));
    act(() => vi.advanceTimersByTime(500));
    expect(readFileSync(path, "utf8")).toBe(stored);
    expect(result.current.value).toBe("unsaved edit");
    expect(result.current.error).toContain("changed");
    expect(result.current.error).not.toContain("다른 초안");
    unmount();
    expect(readFileSync(path, "utf8")).toBe(stored);
    expect(output.mock.calls.flat().join("")).not.toContain("unsaved edit");
  } finally {
    output.mockRestore();
    vi.useRealTimers();
  }
});

it("preserves the original bytes when a draft is opened without edits", () => {
  const root = mkdtempSync(join(tmpdir(), "composer-unedited-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const path = composerPath("unchanged");
  const original = '{"history":["prior"],"draft":"미전송"}\n';
  mkdirSync(dirname(path));
  writeFileSync(path, original);
  const { unmount } = renderHook(() => useComposer("unchanged"));
  unmount();
  expect(readFileSync(path, "utf8")).toBe(original);
});

it.each(["close", "switch"])("keeps a private recovery copy on immediate %s after a conflict", (action) => {
  const root = mkdtempSync(join(tmpdir(), "composer-recover-"));
  roots.push(root);
  vi.stubEnv("DECEPTICON_STATE_DIR", root);
  const path = composerPath("first");
  mkdirSync(dirname(path));
  writeFileSync(path, '{"draft":"first","history":["earlier"]}');
  const output = vi.spyOn(process.stderr, "write").mockImplementation(() => true);
  try {
    const { result, rerender, unmount } = renderHook((key: string) => useComposer(key), {
      initialProps: "first",
    });
    writeFileSync(path, '{"draft":"second","history":[]}');
    act(() => result.current.replace("새로 편집한 초안"));
    if (action === "switch") {
      rerender("other");
      expect(result.current.value).toBe("");
    }
    unmount();
    expect(loadComposer(path).draft).toBe("second");
    const copies = readdirSync(dirname(path)).filter(name => name !== basename(path));
    expect(copies).toHaveLength(1);
    const copy = join(dirname(path), copies[0]);
    expect(loadComposer(copy)).toEqual({ draft: "새로 편집한 초안", history: [] });
    if (process.platform !== "win32") expect(statSync(copy).mode & 0o077).toBe(0);
    const warning = output.mock.calls.flat().join("");
    expect(warning).toContain(copies[0]);
    expect(warning).not.toContain("새로 편집한 초안");
  } finally {
    output.mockRestore();
  }
});
