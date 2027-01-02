/** Validate saved conversation data before it can be displayed. */
import type { ThreadState } from "@langchain/langgraph-sdk";

export class SessionScopeError extends Error {
  constructor(readonly threadId: string, message: string) { super(message); this.name = "SessionScopeError"; }
}

export function checkStateIdentity(threadId: string, state: ThreadState): void {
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
