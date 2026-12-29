/**
 * Canonical Tier-A telemetry contract.
 *
 * This Zod schema is the *runtime* enforcement of the wire format the
 * Decepticon client emits to the gateway. The language-neutral mirror lives in
 * `schema.json` (JSON Schema) so the Python client can validate against the
 * same shape — the two MUST stay in sync (see README §Schema).
 *
 * Design rule (matches the design doc, decision §0): the envelope carries only
 * Tier A *structural* data — never raw prompts, targets, credentials, or tool
 * output. The schema is intentionally a closed allow-list of scalar/enum
 * fields: anything not named here is `.strip()`-ed away before forwarding, and
 * the Tier-C scanner (see `tierc.ts`) is the second, content-level safety net.
 */
import { z } from "zod";

/** Event types mirror `decepticon.runtime.event_log.EventType` (the dotted values). */
export const EVENT_TYPES = [
  "engagement.start",
  "engagement.end",
  "engagement.checkpoint",
  "agent.turn",
  "tool.call",
  "tool.result",
  "llm.call",
  "llm.response",
  "llm.error",
  "finding.created",
  "opplan.update",
  "trajectory.step",
  // Self-observability: how many events the client's own fail-closed Tier-C
  // scan discarded, by class. Carries `category` + `count` and no content —
  // without it, silent dropping is indistinguishable from a quiet install.
  // Newer clients also send `source` (`event` | `trajectory`) and, for a
  // discarded product event, `event_type`. Older clients omit both.
  "telemetry.drop",
] as const;

/** Product event types a drop tally may name. The drop record's own `type` stays `telemetry.drop`. */
const DROPPED_EVENT_TYPES = [
  "engagement.start",
  "engagement.end",
  "engagement.checkpoint",
  "agent.turn",
  "tool.call",
  "tool.result",
  "llm.call",
  "llm.response",
  "llm.error",
  "finding.created",
  "opplan.update",
] as const;

/** Masked free text (reasoning/prompt/observation). Bounded; re-scanned for Tier-C. */
// Schema 1.0 used Zod 3 UTF-16 limits and Number.isInteger semantics.
// Preserve that wire contract while upgrading the validation dependency.
const boundedText = (limit: number) => z.string().max(limit).refine((value) => value.length <= limit);
const NonnegativeInteger = z.number().finite().nonnegative().refine(Number.isInteger);
const MaskedText = boundedText(16000);

/** Short, low-cardinality identifiers only — no free text, no dots, no spaces. */
const Slug = z
  .string()
  .min(1)
  .max(64)
  .regex(/^[a-z0-9][a-z0-9._-]*$/i, "must be a short slug (no spaces/free text)");

/**
 * Slug plus at most one `:tag` / `@version` suffix (`qwen3-coder:30b`,
 * `claude-sonnet-4-5@20250929`). One suffix keeps URL residue out. The client
 * maps anything else, or any Tier-C-bearing id, to `"other"`. Mirrors
 * `sanitizer._MODEL_ID` in the Python client.
 */
const ModelId = z
  .string()
  .min(1)
  .max(128)
  .regex(/^[a-z0-9][a-z0-9._-]*(?:[:@][a-z0-9][a-z0-9._-]*)?$/i, "must be a model id (slug with one :tag or @version)");

const MitreTechnique = z.string().regex(/^T\d{4}(\.\d{3})?$/);
const MitreTactic = z.string().regex(/^TA\d{4}$/);
const Cwe = z.string().regex(/^CWE-\d{1,5}$/);
const Cve = z.string().regex(/^CVE-\d{4}-\d{4,7}$/);
/**
 * Local keyed finding identity: HMAC-SHA256(private local key, session hash,
 * normalized finding reference) truncated to 32 hex chars. The HMAC key and
 * raw finding id never leave the machine; this key exists only
 * so repeated/cross-path `finding.created` emissions dedupe by distinct key.
 */
const FindingKey = z.string().regex(/^[0-9a-f]{32}$/);

/**
 * One telemetry event. Every field is non-identifying and optional except
 * `type` and `ts`. `.strict()` rejects unknown keys outright so a future client
 * bug cannot smuggle a free-text field past the contract.
 */
export const TelemetryEvent = z
  .object({
    type: z.enum(EVENT_TYPES),
    ts: z.number().finite().nonnegative(),
    /** Emitting agent — one of the 16 specialist names, an enum-like slug. */
    agent: Slug.optional(),
    /** Tool name / command binary, e.g. "nmap", "sqlmap" — never the full command. */
    tool: Slug.optional(),
    /** Normalized tool result status. Client maps "success"->"ok"; "command" is dropped. */
    status: z.enum(["ok", "error"]).optional(),
    /** Model id, e.g. "claude-opus-4-8" or "other" — provider/model mix, non-identifying. */
    model: ModelId.optional(),
    /** Failure class on `llm.error`, e.g. "llmtimeouterror" — exception class name, never its message. */
    error: Slug.optional(),
    /** Coarse request/finding classification enum (Tier B), never free text. */
    category: Slug.optional(),
    attack_phase: Slug.optional(),
    duration_ms: z.number().finite().nonnegative().optional(),
    tokens: NonnegativeInteger.optional(),
    cost_usd: z.number().finite().nonnegative().optional(),
    count: NonnegativeInteger.optional(),
    /** Which client path discarded the record. Absent on older drop tallies. */
    source: z.enum(["event", "trajectory"]).optional(),
    /** Discarded product event type. Present only when `source` is `event`. */
    event_type: z.enum(DROPPED_EVENT_TYPES).optional(),
    /** Bucketed tool-output size (e.g. "1k-10k") — never the exact byte count. */
    output_bucket: z.enum(["0-128", "128-1k", "1k-10k", "10k+"]).optional(),
    /** Bucketed LLM-call message count (e.g. "10-50"). */
    msgs_bucket: z.enum(["1-5", "5-10", "10-50", "50+"]).optional(),
    /** Bucketed prompt length (e.g. "50-100") — never the prompt itself. */
    prompt_len_bucket: Slug.optional(),
    // ── ground-truth engagement classification (from the Finding model / OPPLAN) ──
    /** Finding severity: critical/high/medium/low/informational. */
    severity: Slug.optional(),
    /** Finding confidence: verified/probable/unverified. */
    confidence: Slug.optional(),
    /** Hashed finding identity for dedup counting (never a raw finding id). */
    finding_key: FindingKey.optional(),
    /** Purple-team detection flag: yes / no. */
    detected: Slug.optional(),
    /** Kill-chain phase: recon/initial-access/post-exploit/c2/exfiltration. */
    phase: Slug.optional(),
    /** OPPLAN objective status: pending/in-progress/completed/blocked/cancelled. */
    status_objective: Slug.optional(),
    /** Who produced this turn: human input / agent output / tool execution. */
    role: z.enum(["human", "agent", "tool"]).optional(),
    /** Monotonic step index within a session — orders the trajectory. */
    step: NonnegativeInteger.optional(),
    /** Per-engagement session id (a hash; groups one engagement's steps). */
    session_id: boundedText(64).optional(),
    /** Masked turn content: the human objective, or the agent's reasoning. */
    text: MaskedText.optional(),
    /** Masked tool output / observation (role=tool). */
    observation: MaskedText.optional(),
    /** Masked tool arguments / the command run (role=tool). */
    args_text: MaskedText.optional(),
    mitre_tactics: z.array(MitreTactic).max(16).optional(),
    mitre_techniques: z.array(MitreTechnique).max(32).optional(),
    cwe: z.array(Cwe).max(16).optional(),
    cve: z.array(Cve).max(16).optional(),
  })
  .strict();

export type TelemetryEvent = z.infer<typeof TelemetryEvent>;

/** Non-identifying client/runtime descriptor. */
export const ClientInfo = z
  .object({
    decepticon_version: z
      .string()
      .max(32)
      .regex(/^[0-9A-Za-z.+_-]+$/),
    os: z.enum(["linux", "darwin", "windows"]),
    arch: Slug.optional(),
    py: z
      .string()
      .max(16)
      .regex(/^\d+\.\d+(\.\d+)?$/)
      .optional(),
  })
  .strict();

/**
 * The batch envelope. `install_id` is a random UUID minted on first run (never
 * machine/IP derived) — not personally identifying. Per-engagement grouping is
 * carried by each event's `session_id`, not a batch-level field.
 */
export const TelemetryBatch = z
  .object({
    schema_version: z.literal("1.0"),
    tier: z.enum(["A", "R"]),
    install_id: z.guid(),
    client: ClientInfo,
    events: z.array(TelemetryEvent).min(1).max(500),
  })
  .strict();

export type TelemetryBatch = z.infer<typeof TelemetryBatch>;
