import { invoke } from "@tauri-apps/api/core";

export type Connection = { state: "checking" | "available" | "unavailable" | "incompatible"; detail: string };
export type Session = { threadId: string; assistantId: string; updatedAt: string; status: string };

const MAX_BYTES = 65_536;
async function boundedJson(path: string, init?: RequestInit): Promise<unknown> {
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
      if (length > MAX_BYTES) throw new Error("Local Quantum response is too large.");
      chunks.push(next.value);
    }
  } finally { await reader.cancel().catch(() => {}); }
  const body = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) { body.set(chunk, offset); offset += chunk.byteLength; }
  return JSON.parse(new TextDecoder().decode(body)) as unknown;
}

export async function connection(): Promise<Connection> {
  if ("__TAURI_INTERNALS__" in window) return invoke<Connection>("quantum_status");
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

export async function sessions(engagement: string, workspacePath: string): Promise<Session[]> {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(engagement)) throw new Error("Enter a valid engagement name.");
  if (workspacePath !== "/workspace" && workspacePath !== `/workspace/${engagement}`) throw new Error("Choose a supported runtime workspace.");
  if ("__TAURI_INTERNALS__" in window) return invoke<Session[]>("quantum_sessions", { engagement, legacy: workspacePath !== "/workspace" });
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
