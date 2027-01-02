/**
 * @decepticon/streaming — Shared LangGraph streaming infrastructure.
 *
 * Provides the canonical event types, stream configuration, and utility
 * functions used by the terminal client and other authorized API consumers.
 *
 * Built to ESM via tsc; relative specifiers carry the `.js` suffix so
 * Node's ESM resolver accepts the emitted dist/ at runtime (TypeScript
 * consumers resolve the source via package `exports`).
 */

// Types
export type { SubagentCustomEvent, SubagentEventType, StreamEvent } from "./types.js";

// Constants
export { STREAM_OPTIONS } from "./constants.js";

// Utilities
export { extractText, stripResultTags } from "./utils.js";

// Session derivation
export type { SubAgentSession } from "./sessions.js";
export { deriveSubAgentSessions } from "./sessions.js";

// Engagement scope readiness
export { machineScopeTargets } from "./scope.js";
