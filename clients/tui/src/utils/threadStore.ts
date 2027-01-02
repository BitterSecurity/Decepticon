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
function clientConfig() {
  return quantumClientConfig(process.env.DECEPTICON_API_URL || "http://localhost:2024");
}
function getClient(): Client {
  return client ??= new Client(clientConfig());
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
const invalidPage = "Invalid session page. Refresh the session list.";

function pageNumber(headers: Headers, name: string): number | undefined {
  const raw = headers.get(name);
  if (raw === null) return undefined;
  const value = Number(raw);
  if (!/^\d+$/.test(raw) || !Number.isSafeInteger(value)) throw new Error(invalidPage);
  return value;
}

export async function listThreads(options: ThreadListOptions = {}): Promise<ThreadEntry[]> {
  const scope = options.scope ?? "current";
  const metadata: Record<string, unknown> = {};
  if (scope === "current") metadata.engagement_name = process.env.DECEPTICON_ENGAGEMENT ?? "";
  if (options.assistantId) metadata.assistantId = options.assistantId;
  // The SDK returns only the JSON body. Keep response headers local to this
  // traversal so concurrent searches cannot overwrite one another's offsets.
  const config = clientConfig();
  let headers = new Headers();
  const searchClient = new Client({
    ...config,
    callerOptions: {
      ...config.callerOptions,
      fetch: async (...args: Parameters<typeof fetch>) => {
        const response = await fetch(...args);
        headers = response.headers;
        return response;
      },
    },
  });
  const result: ThreadEntry[] = [];
  const seen = new Set<string>();
  let offset = options.offset ?? 0;
  const limit = options.limit ?? 100;
  let minimumTotal = 0;
  let boundary: ThreadEntry | undefined;
  for (;;) {
    const page = await searchClient.threads.search({ metadata, sortBy: "updated_at", sortOrder: "desc", limit, offset });
    if (!Array.isArray(page) || page.length > limit) throw new Error(invalidPage);
    const end = offset + page.length;
    const next = pageNumber(headers, "x-pagination-next");
    const total = pageNumber(headers, "x-pagination-total");
    // QuantumAgent reports a lower bound (end + 1) while more rows exist.
    if (next !== undefined && (next !== end || page.length !== limit)) throw new Error(invalidPage);
    if (next !== undefined) minimumTotal = Math.max(minimumTotal, end + 1);
    if (total !== undefined && total < Math.max(minimumTotal, end)) throw new Error(invalidPage);
    minimumTotal = total ?? minimumTotal;
    if (page.length < limit && end < minimumTotal) throw new Error(invalidPage);
    // A deletion before the offset can skip a session without repeating an
    // ID or contradicting the server's lower-bound total. Read one row twice
    // and validate it before filtering legacy entries or returning a list.
    if (boundary && (!page[0] || page[0].thread_id !== boundary.threadId ||
        !sameEntry(boundary, entry(page[0])))) throw new Error(invalidPage);
    for (let i = boundary ? 1 : 0; i < page.length; i++) {
      const row = page[i];
      const id = row?.thread_id;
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
      boundary = thread;
      if (scope !== "legacy" || thread.legacyMetadata) result.push(thread);
    }
    if (options.limit !== undefined || page.length < limit || end === total) return result;
    offset = end - 1;
  }
}
export async function loadThreadByIndex(index: number): Promise<ThreadEntry | null> {
  return (await listThreads({ limit: 1, offset: index }))[0] ?? null;
}
export class SessionScopeError extends Error {
  constructor(readonly threadId: string, message: string) { super(message); this.name = "SessionScopeError"; }
}
async function fetchEntry(threadId: string, signal?: AbortSignal, reader = getClient()): Promise<ThreadEntry> {
  const thread = await reader.threads.get(threadId, { signal });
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
  // QuantumAgent also returns the IDs outside the SDK's checkpoint objects.
  // Older servers may omit either copy, but conflicting revisions are unsafe.
  const ids = state as ThreadState & { checkpoint_id?: unknown; parent_checkpoint_id?: unknown };
  for (const [ref, id] of [
    [state.checkpoint, ids.checkpoint_id],
    [state.parent_checkpoint, ids.parent_checkpoint_id],
  ] as const) {
    const nested = ref?.checkpoint_id;
    if ((ref != null && ref.thread_id !== threadId) ||
        [id, nested].some(value => value != null && (typeof value !== "string" || !/[^\p{White_Space}\uFEFF]/u.test(value))) ||
        (id != null && nested != null && id !== nested)) {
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

const sessionChanged = "Session changed. Refresh the list and review it again.";

// Only the individual thread response describes the resource being patched.
// A checkpoint, list or concurrent request can have a different validator.
async function reviewedEntry(threadId: string, config: ReturnType<typeof clientConfig>) {
  const responseInfo: { tag: string | null } = { tag: null };
  const reader = new Client({
    ...config,
    callerOptions: {
      ...config.callerOptions,
      fetch: async (...args: Parameters<typeof fetch>) => {
        const response = await fetch(...args);
        responseInfo.tag = response.headers.get("etag");
        return response;
      },
    },
  });
  const saved = await fetchEntry(threadId, undefined, reader);
  const { tag } = responseInfo;
  if (tag !== null && !/^"[^"\s]*"$/.test(tag)) throw new SessionScopeError(threadId, sessionChanged);
  return { saved, tag };
}

function sameEntry(a: ThreadEntry, b: ThreadEntry): boolean {
  return a.threadId === b.threadId && a.lastUsed === b.lastUsed &&
    a.title === b.title && a.assistantId === b.assistantId &&
    a.engagementName === b.engagementName && a.workspacePath === b.workspacePath;
}

function checkSelection(selected: ThreadEntry, current: ThreadEntry): void {
  if (!sameEntry(selected, current)) throw new SessionScopeError(current.threadId, sessionChanged);
}

/** Explicit user-confirmed adoption; callers must show the target engagement first. */
export async function claimLegacyThread(threadId: string, selected?: ThreadEntry): Promise<ThreadEntry> {
  const config = clientConfig();
  const { saved, tag } = await reviewedEntry(threadId, config);
  if (selected) checkSelection(selected, saved);
  if (!saved.legacyMetadata) return validateThread(threadId);
  if (!["soundwave", "decepticon", "autobot"].includes(saved.assistantId)) throw new SessionScopeError(threadId, "Legacy session has no supported assistant; metadata must be repaired before adoption.");
  if (saved.workspacePath && !acceptsRuntimeWorkspace(saved.workspacePath)) {
    throw new SessionScopeError(threadId, "Legacy session belongs to a different workspace.");
  }
  const target = { ...saved, engagementName: process.env.DECEPTICON_ENGAGEMENT ?? "", workspacePath: runtimeWorkspace() };
  const state = await new Client(config).threads.getState(threadId);
  checkSavedState(target, state);
  const latest = await reviewedEntry(threadId, config);
  checkSelection(saved, latest.saved);
  if (tag !== latest.tag) throw new SessionScopeError(threadId, sessionChanged);
  // Older servers return no ETag on either read. Never downgrade a guarded
  // write or let the SDK retry a failed precondition.
  const writer = new Client({
    ...config,
    defaultHeaders: { ...config.defaultHeaders, ...(tag ? { "If-Match": tag } : {}) },
    callerOptions: { ...config.callerOptions, maxRetries: 0 },
  });
  try {
    await writer.threads.update(threadId, { metadata: {
      engagement_name: target.engagementName,
      workspace_path: target.workspacePath,
      assistantId: target.assistantId,
    } });
  } catch (error) {
    if (error instanceof Error && "status" in error && error.status === 412) {
      throw new SessionScopeError(threadId, sessionChanged);
    }
    throw error;
  }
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
