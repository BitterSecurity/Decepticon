// @vitest-environment jsdom
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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
