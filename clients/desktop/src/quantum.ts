import { invoke } from "@tauri-apps/api/core";

export type Connection = { state: "checking" | "available" | "authenticated" | "unavailable" | "incompatible"; detail: string; engagement?: string | null; workspacePath?: string | null; run?: OwnedRun | null };
export type Session = { threadId: string; assistantId: string; updatedAt: string; status: string };
export type TranscriptMessage = { role: "human" | "ai"; text: string };
export type Transcript = { threadId: string; checkpointId: string | null; messages: TranscriptMessage[]; pendingNodes: string[]; truncated: boolean };
export type OwnedRun = { threadId: string; runId: string; assistantId: "soundwave"; status: "pending" | "running" | "cancel_requested" | "success" | "error" | "interrupted" | "timeout" | "rolled_back" };

export async function startPlanning(message: string, threadId: string | null): Promise<OwnedRun> {
  if (!nativeDesktop()) throw new Error("Open the native app to start a local planning run.");
  return invoke<OwnedRun>("owned_start_planning", { message, threadId });
}

export async function planningRunStatus(): Promise<OwnedRun | null> {
  if (!nativeDesktop()) return null;
  return invoke<OwnedRun | null>("owned_run_status");
}

export async function cancelPlanningRun(): Promise<OwnedRun> {
  if (!nativeDesktop()) throw new Error("Open the native app to cancel the local run.");
  return invoke<OwnedRun>("owned_cancel_run");
}

export async function forgetExitedProcess(): Promise<void> {
  if (!nativeDesktop()) return;
  await invoke("owned_forget_exited");
}

const MAX_BYTES = 65_536;
async function boundedJson(path: string, init?: RequestInit, maxBytes = MAX_BYTES): Promise<unknown> {
  const response = await fetch(path, { ...init, signal: AbortSignal.timeout(4_000), redirect: "error" });
  if (!response.ok) throw new Error(`Local Quantum returned ${response.status}.`);
  const reader = response.body?.getReader();
  if (!reader) throw new Error("Local Quantum returned no body.");
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      const next = await reader.read();
      if (next.done) break;
      length += next.value.byteLength;
      if (length > maxBytes) throw new Error("Local Quantum response is too large.");
      chunks.push(next.value);
    }
  } finally { await reader.cancel().catch(() => {}); }
  const body = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { body.set(chunk, offset); offset += chunk.byteLength; }
  return JSON.parse(new TextDecoder().decode(body)) as unknown;
}

export async function connection(): Promise<Connection> {
  if ("__TAURI_INTERNALS__" in window) return invoke<Connection>("owned_status");
  try {
    const value = await boundedJson("/quantum/_decepticon/local/protocol");
    if (!value || typeof value !== "object") throw new Error("Invalid local protocol.");
    const protocol = value as Record<string, unknown>;
    if (protocol.schemaVersion !== 1 || protocol.runtime !== "quantum-rust") return { state: "incompatible", detail: "The local service has another protocol." };
    return { state: "available", detail: "Rust Quantum API responds on this device. Service ownership is not verified." };
  } catch {
    return { state: "unavailable", detail: "Start the local Rust Quantum API to read sessions." };
  }
}

export function nativeDesktop(): boolean { return "__TAURI_INTERNALS__" in window; }

export async function connectOwned(engagement: string, workspacePath: string): Promise<Connection> {
  if (!nativeDesktop()) throw new Error("Open the native app to start the local process.");
  return invoke<Connection>("owned_connect", { engagement, legacy: workspacePath !== "/workspace" });
}

export async function disconnectOwned(): Promise<void> {
  if (nativeDesktop()) await invoke("owned_disconnect");
}

export async function sessions(engagement: string, workspacePath: string): Promise<Session[]> {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(engagement)) throw new Error("Enter a valid engagement name.");
  if (workspacePath !== "/workspace" && workspacePath !== `/workspace/${engagement}`) throw new Error("Choose a supported runtime workspace.");
  if (nativeDesktop()) return invoke<Session[]>("owned_sessions", { engagement, legacy: workspacePath !== "/workspace" });
  const value = await boundedJson("/quantum/threads/search", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ metadata: { engagement_name: engagement, workspace_path: workspacePath }, sort_by: "updated_at", sort_order: "desc", limit: 20, offset: 0 }),
  });
  if (!Array.isArray(value) || value.length > 20) throw new Error("Local Quantum returned an invalid session page.");
  const seen = new Set<string>();
  return value.map((row): Session => {
    if (!row || typeof row !== "object") throw new Error("Local Quantum returned an invalid session.");
    const record = row as Record<string, unknown>;
    const metadata = record.metadata as Record<string, unknown> | undefined;
    if (metadata?.engagement_name !== engagement || metadata.workspace_path !== workspacePath ||
        typeof record.thread_id !== "string" || !/^[0-9a-f-]{36}$/i.test(record.thread_id) || seen.has(record.thread_id) ||
        typeof record.updated_at !== "string" || typeof (metadata.assistantId ?? metadata.decepticon_assistant) !== "string") {
      throw new Error("Local Quantum returned a session outside this scope.");
    }
    seen.add(record.thread_id);
    const assistantId = metadata.assistantId ?? metadata.decepticon_assistant;
    if (!["decepticon", "soundwave", "autohunt", "autobot"].includes(assistantId as string) || Number.isNaN(Date.parse(record.updated_at))) throw new Error("Local Quantum returned unsupported session metadata.");
    return { threadId: record.thread_id, assistantId: assistantId as string, updatedAt: record.updated_at, status: typeof record.status === "string" ? record.status : "unknown" };
  });
}

function shortenText(value: string): { text: string; shortened: boolean } {
  const chars = [...value];
  return { text: chars.slice(0, 8192).join(""), shortened: chars.length > 8192 };
}

function textContent(value: unknown): { text: string; shortened: boolean } | null {
  if (typeof value === "string") return shortenText(value);
  if (!Array.isArray(value)) return null;
  const full = value.filter((part): part is { type: "text"; text: string } => part?.type === "text" && typeof part.text === "string")
    .map(part => part.text).join("\n");
  return shortenText(full);
}

export async function transcript(threadId: string, engagement: string, workspacePath: string): Promise<Transcript> {
  if (!/^[0-9a-f-]{36}$/i.test(threadId) || !/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(engagement) ||
      (workspacePath !== "/workspace" && workspacePath !== `/workspace/${engagement}`)) throw new Error("Choose a valid scoped session.");
  if (nativeDesktop()) return invoke<Transcript>("owned_transcript", { threadId, engagement, legacy: workspacePath !== "/workspace" });
  const record = await boundedJson(`/quantum/threads/${threadId}`) as Record<string, unknown>;
  const metadata = record?.metadata as Record<string, unknown> | undefined;
  if (record?.thread_id !== threadId || metadata?.engagement_name !== engagement || metadata.workspace_path !== workspacePath) {
    throw new Error("Local Quantum returned a session outside this scope.");
  }
  const state = await boundedJson(`/quantum/threads/${threadId}/state`, undefined, 1_048_576) as Record<string, unknown>;
  const values = state?.values as Record<string, unknown> | undefined;
  if (!values || (values.engagement_name !== undefined && values.engagement_name !== engagement) ||
      (values.workspace_path !== undefined && values.workspace_path !== workspacePath) ||
      (values.messages !== undefined && !Array.isArray(values.messages)) || !Array.isArray(state.next)) {
    throw new Error("Local Quantum returned an invalid scoped checkpoint.");
  }
  const rawMessages = (values.messages ?? []) as unknown[];
  const pendingNodes = state.next;
  if (pendingNodes.length > 32 || pendingNodes.some(node => typeof node !== "string" || node.length > 128)) throw new Error("Local Quantum returned invalid next nodes.");
  let truncated = rawMessages.length > 200;
  const messages = rawMessages.slice(-200).flatMap((raw): TranscriptMessage[] => {
    if (!raw || typeof raw !== "object") return [];
    const message = raw as Record<string, unknown>;
    if (message.type !== "human" && message.type !== "ai") return [];
    const content = textContent(message.content);
    if (!content) return [];
    truncated ||= content.shortened;
    return content.text.trim() ? [{ role: message.type, text: content.text }] : [];
  });
  if (typeof state.checkpoint_id === "string" && state.checkpoint_id.length > 128) throw new Error("Local Quantum returned an invalid checkpoint ID.");
  return { threadId, checkpointId: typeof state.checkpoint_id === "string" ? state.checkpoint_id : null,
    messages, pendingNodes: pendingNodes as string[], truncated };
}
