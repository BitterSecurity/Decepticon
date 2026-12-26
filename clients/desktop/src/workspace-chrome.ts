import { invoke, isTauri } from "@tauri-apps/api/core";

/** Manul `bridge.workspaceChrome` — native title bar and Windows frame track habitat night. */
export async function workspaceChrome(show: boolean, dark: boolean, back: boolean, forward: boolean) {
  if (!isTauri()) return;
  await invoke<void>("workspace_chrome", { show, dark, back, forward });
}