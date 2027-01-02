/**
 * @decepticon/streaming — Client stream event helpers.
 *
 * Provides event shapes, stream options, and client-side helpers used by
 * the terminal client. The backend owns the events on the wire.
 *
 * Built to ESM via tsc; relative specifiers carry the `.js` suffix so
 * Node's ESM resolver accepts the emitted dist/ at runtime.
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
