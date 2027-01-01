import { runtimeWorkspace, acceptsRuntimeWorkspace } from "./runtimeWorkspace.js";
import { Client, type ThreadState } from "@langchain/langgraph-sdk";
import { quantumClientConfig } from "./apiAuth.js";

export interface ThreadEntry {
  readonly threadId: string;
  readonly assistantId: string;
  readonly lastUsed: string;
  readonly title: string;
  readonly engagementName?: string;
  readonly workspacePath?: string;
  readonly legacyMetadata: boolean;
}
export interface ThreadListOptions {
  readonly scope?: "current" | "all" | "legacy";
  readonly limit?: number;
  readonly offset?: number;
  readonly assistantId?: string;
}
let client: Client | undefined;
function getClient(): Client {
  const apiUrl = process.env.DECEPTICON_API_URL || "http://localhost:2024";
  return client ??= new Client(quantumClientConfig(apiUrl));
}
function entry(thread: { thread_id: string; updated_at: string; metadata?: Record<string, unknown> | null }): ThreadEntry {
  const metadata = thread.metadata ?? {};
  // Invalid scope fields must never turn a scoped record into a legacy one.
  if ((metadata.engagement_name !== undefined && typeof metadata.engagement_name !== "string") ||
      (metadata.workspace_path !== undefined && typeof metadata.workspace_path !== "string")) {
    throw new SessionScopeError(thread.thread_id, "Invalid session scope metadata.");
  }
  const engagementName = metadata.engagement_name;
  return {
    threadId: thread.thread_id,
    assistantId: typeof metadata.assistantId === "string" ? metadata.assistantId : typeof metadata.decepticon_assistant === "string" ? metadata.decepticon_assistant : "",
    title: typeof metadata.title === "string" ? metadata.title : `Session ${thread.thread_id.slice(0, 8)}`,
    lastUsed: thread.updated_at,
    engagementName,
    workspacePath: metadata.workspace_path,
    legacyMetadata: engagementName === undefined,
  };
}
export async function saveThread(threadId: string, assistantId: string, title: string, workspacePath = runtimeWorkspace()): Promise<void> {
  await getClient().threads.update(threadId, { metadata: threadMetadata(assistantId, title, workspacePath) });
}
export function threadMetadata(assistantId: string, title: string, workspacePath = runtimeWorkspace()): Record<string, string> {
  return {
    assistantId, title: title.slice(0, 100), lastUsed: new Date().toISOString(),
    engagement_name: process.env.DECEPTICON_ENGAGEMENT ?? "",
    workspace_path: workspacePath,
  };
}
export async function touchThread(threadId: string): Promise<void> {
  await getClient().threads.update(threadId, { metadata: { lastUsed: new Date().toISOString() } });
}
export async function listThreads(options: ThreadListOptions = {}): Promise<ThreadEntry[]> {
  const scope = options.scope ?? "current";
  const metadata: Record<string, unknown> = {};
  if (scope === "current") metadata.engagement_name = process.env.DECEPTICON_ENGAGEMENT ?? "";
  if (options.assistantId) metadata.assistantId = options.assistantId;
  const result: ThreadEntry[] = [];
  const seen = new Set<string>();
  let offset = options.offset ?? 0;
  const limit = options.limit ?? 100;
  for (;;) {
    const page = await getClient().threads.search({ metadata, sortBy: "updated_at", sortOrder: "desc", limit, offset });
    for (const row of page) {
      const id = row.thread_id;
      if (typeof id !== "string" || !id.trim() || seen.has(id)) {
        throw new Error("Invalid or repeated session ID. Refresh the session list.");
      }
      seen.add(id);
      const thread = entry(row);
      if ((options.assistantId && thread.assistantId !== options.assistantId) ||
          (scope === "current" && (thread.engagementName !== metadata.engagement_name ||
            (thread.workspacePath && !acceptsRuntimeWorkspace(thread.workspacePath))))) {
        throw new Error("Session list scope mismatch.");
      }
      if (scope !== "legacy" || thread.legacyMetadata) result.push(thread);
    }
    if (options.limit !== undefined || page.length < limit) return result;
    offset += page.length;
  }
}
export async function loadThreadByIndex(index: number): Promise<ThreadEntry | null> {
  return (await listThreads({ limit: 1, offset: index }))[0] ?? null;
}
export class SessionScopeError extends Error {
  constructor(readonly threadId: string, message: string) { super(message); this.name = "SessionScopeError"; }
}
async function fetchEntry(threadId: string, signal?: AbortSignal): Promise<ThreadEntry> {
  const thread = await getClient().threads.get(threadId, { signal });
  if (!threadId.trim() || thread.thread_id !== threadId) {
    throw new SessionScopeError(threadId, "Session identity mismatch.");
  }
  return entry(thread);
}

function checkStateIdentity(threadId: string, state: ThreadState): void {
  if (!state?.values || typeof state.values !== "object" || Array.isArray(state.values)) {
    throw new SessionScopeError(threadId, "Invalid saved session state.");
  }
  const messages = state.values.messages;
  if (messages != null && (!Array.isArray(messages) ||
      messages.some(message => !message || typeof message !== "object" || Array.isArray(message)))) {
    throw new SessionScopeError(threadId, "Invalid saved messages.");
  }
  // Empty and older states may omit the references entirely.
  for (const ref of [state.checkpoint, state.parent_checkpoint]) {
    if (ref != null && ref.thread_id !== threadId) {
      throw new SessionScopeError(threadId, "Session identity mismatch.");
    }
  }
}

export async function validateThread(threadId: string, signal?: AbortSignal): Promise<ThreadEntry> {
  const saved = await fetchEntry(threadId, signal);
  if (saved.legacyMetadata) throw new SessionScopeError(threadId, "Legacy session has no engagement metadata. Review and migrate its metadata before resuming.");
  if (saved.engagementName !== (process.env.DECEPTICON_ENGAGEMENT ?? "") ||
      (saved.workspacePath && !acceptsRuntimeWorkspace(saved.workspacePath))) {
    throw new SessionScopeError(threadId, "Session belongs to a different engagement or workspace. Open that engagement to resume.");
  }
  if (!["soundwave", "decepticon", "autobot", "decepticon_intake"].includes(saved.assistantId)) throw new SessionScopeError(threadId, "Session assistant metadata is missing or unsupported.");
  return saved;
}

/** Explicit user-confirmed adoption; callers must show the target engagement first. */
export async function claimLegacyThread(threadId: string): Promise<ThreadEntry> {
  const saved = await fetchEntry(threadId);
  if (!saved.legacyMetadata) return validateThread(threadId);
  if (!["soundwave", "decepticon", "autobot"].includes(saved.assistantId)) throw new SessionScopeError(threadId, "Legacy session has no supported assistant; metadata must be repaired before adoption.");
  if (saved.workspacePath && !acceptsRuntimeWorkspace(saved.workspacePath)) {
    throw new SessionScopeError(threadId, "Legacy session belongs to a different workspace.");
  }
  const target = { ...saved, engagementName: process.env.DECEPTICON_ENGAGEMENT ?? "", workspacePath: runtimeWorkspace() };
  const state = await getClient().threads.getState(threadId);
  checkSavedState(target, state);
  // ThreadPatch merges metadata. Do not regenerate the title or last-used date.
  await getClient().threads.update(threadId, { metadata: {
    engagement_name: target.engagementName,
    workspace_path: target.workspacePath,
    assistantId: target.assistantId,
  } });
  return validateThread(threadId);
}

/** Read a scoped checkpoint for diagnostics without running or mutating it. */
export async function readThreadSnapshot(threadId: string): Promise<unknown> {
  const signal = AbortSignal.timeout(10_000);
  const saved = await validateThread(threadId, signal);
  const state = await getClient().threads.getState(threadId, undefined, { signal });
  checkSavedState(saved, state);
  return state;
}

/** Validate the response before displaying any stored messages or questions. */
export function checkSavedState(saved: ThreadEntry, state: ThreadState): void {
  checkStateIdentity(saved.threadId, state);
  const values = state.values;
  if (("engagement_name" in values && values.engagement_name != null && values.engagement_name !== "" && values.engagement_name !== saved.engagementName) ||
      ("workspace_path" in values && values.workspace_path != null && values.workspace_path !== "" && values.workspace_path !== (saved.workspacePath ?? runtimeWorkspace()))) {
    throw new SessionScopeError(saved.threadId, "Checkpoint belongs to a different engagement or workspace.");
  }
}
