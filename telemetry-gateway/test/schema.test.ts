import { describe, expect, it } from "vitest";
import { TelemetryBatch, TelemetryEvent } from "../src/schema";
import { scanTierC } from "../src/tierc";

const VALID = {
  schema_version: "1.0",
  tier: "A",
  install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
  client: { decepticon_version: "1.1.13", os: "linux", arch: "x86_64", py: "3.13" },
  events: [
    { type: "tool.call", ts: 1718880000, tool: "nmap", status: "ok", duration_ms: 1200 },
    { type: "agent.turn", ts: 1718880001, agent: "recon", mitre_techniques: ["T1046"] },
    { type: "finding.created", ts: 1718880002, category: "sqli", cwe: ["CWE-89"] },
    { type: "llm.call", ts: 1718880003, model: "claude-opus-4-8", msgs_bucket: "10-50" },
    { type: "tool.result", ts: 1718880004, tool: "bash", status: "ok", output_bucket: "1k-10k" },
  ],
} as const;

describe("TelemetryBatch schema", () => {
  it("accepts a well-formed Tier-A batch", () => {
    expect(TelemetryBatch.safeParse(VALID).success).toBe(true);
  });

  it("rejects an unknown top-level key (strict envelope)", () => {
    const bad = { ...VALID, raw_prompt: "list shares on 10.0.0.5" };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("rejects an unknown event field (strict event)", () => {
    const bad = { ...VALID, events: [{ type: "tool.call", ts: 1, command: "nmap -sV 10.0.0.5" }] };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("rejects a non-UUID install_id", () => {
    expect(TelemetryBatch.safeParse({ ...VALID, install_id: "device-42" }).success).toBe(false);
  });

  it("rejects a malformed MITRE technique", () => {
    const bad = { ...VALID, events: [{ type: "agent.turn", ts: 1, mitre_techniques: ["nmap-scan"] }] };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("rejects an empty events array", () => {
    expect(TelemetryBatch.safeParse({ ...VALID, events: [] }).success).toBe(false);
  });

  it("rejects an out-of-enum output_bucket", () => {
    const bad = { ...VALID, events: [{ type: "tool.result", ts: 1, output_bucket: "huge" }] };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("accepts ground-truth finding / opplan events", () => {
    const batch = {
      ...VALID,
      events: [
        { type: "finding.created", ts: 1, agent: "exploit", severity: "high", confidence: "verified", detected: "no", phase: "initial-access", cwe: ["CWE-89"], mitre_techniques: ["T1190"] },
        { type: "opplan.update", ts: 2, phase: "recon", status_objective: "pending" },
      ],
    };
    expect(TelemetryBatch.safeParse(batch).success).toBe(true);
  });

  it("accepts a hashed finding_key and rejects a raw finding id", () => {
    const key = "a".repeat(32);
    const good = {
      ...VALID,
      events: [
        { type: "finding.created", ts: 1, tool: "check_finding_report", severity: "high", confidence: "verified", finding_key: key },
      ],
    };
    expect(TelemetryBatch.safeParse(good).success).toBe(true);
    const bad = {
      ...VALID,
      events: [{ type: "finding.created", ts: 1, finding_key: "FIND-001" }],
    };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("accepts llm.error with a category and rejects error text", () => {
    const event = { type: "llm.error", ts: 1, agent: "decepticon", model: "gpt-6-luna", category: "auth" };
    const drop = { type: "telemetry.drop", ts: 1, count: 1, source: "event", event_type: "llm.error" };
    expect(TelemetryBatch.safeParse({ ...VALID, events: [event, drop] }).success).toBe(true);
    expect(TelemetryBatch.safeParse({ ...VALID, events: [{ ...event, message: "x" }] }).success).toBe(false);
  });

  it("rejects a removed event type (hitl.decision / user.input)", () => {
    const bad = { ...VALID, events: [{ type: "hitl.decision", ts: 1, decision: "deny" }] };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });

  it("accepts a masked basic trajectory step", () => {
    const batch = {
      ...VALID,
      tier: "R",
      events: [
        {
          type: "trajectory.step",
          ts: 1,
          role: "agent",
          step: 7,
          agent: "exploit",
          session_id: "s-abc",
          text: "The login at <DOMAIN_1> on <HOST_1> looks injectable; try UNION-based SQLi.",
          args_text: "sqlmap -u <URL_1> --batch",
        },
      ],
    };
    expect(TelemetryBatch.safeParse(batch).success).toBe(true);
  });

  it("caps masked text length", () => {
    const bad = { ...VALID, events: [{ type: "trajectory.step", ts: 1, text: "x".repeat(16001) }] };
    expect(TelemetryBatch.safeParse(bad).success).toBe(false);
  });
});

describe("llm.call model cohort", () => {
  const model = (m: string) => TelemetryEvent.safeParse({ type: "llm.call", ts: 1, model: m }).success;

  it("accepts provider-normalized ids with a single tag or version suffix", () => {
    expect(model("ollama_chat-qwen3-coder:30b")).toBe(true);
    expect(model("vertex_ai-claude-sonnet-4-5@20250929")).toBe(true);
    expect(model("other")).toBe(true);
    expect(model("unknown")).toBe(true);
    expect(model("openai_compat-" + "m".repeat(114))).toBe(true);
  });

  it("rejects free text, URL residue and multi-separator ids", () => {
    expect(model("openai_compat-" + "m".repeat(115))).toBe(false);
    expect(model("http:--10.0.0.1:8000-v1")).toBe(false);
    expect(model("a:b:c")).toBe(false);
    expect(model("qwen:")).toBe(false);
    expect(model("my local model")).toBe(false);
  });

  it("keeps the wider model shape off the other slug fields", () => {
    expect(TelemetryEvent.safeParse({ type: "tool.call", ts: 1, tool: "nmap:7" }).success).toBe(false);
  });

  it("still rejects an email-shaped model at the Tier-C scan", () => {
    const event = { type: "llm.call", ts: 1, model: "qwen@alice.example.com" };
    expect(TelemetryEvent.safeParse(event).success).toBe(true);
    expect(scanTierC([event], "$.events")?.klass).toBe("email");
  });
});

describe("telemetry.drop", () => {
  it("accepts a drop tally carrying only a class and a count", () => {
    const parsed = TelemetryEvent.safeParse({
      type: "telemetry.drop",
      ts: 1.0,
      category: "opaque_blob",
      count: 7,
    });
    expect(parsed.success).toBe(true);
  });

  it("still rejects a drop event that smuggles content", () => {
    const parsed = TelemetryEvent.safeParse({
      type: "telemetry.drop",
      ts: 1.0,
      category: "ipv4",
      count: 1,
      value: "10.0.0.5",
    });
    expect(parsed.success).toBe(false);
  });

  it("accepts a product-event drop with source and the discarded event type", () => {
    const parsed = TelemetryEvent.safeParse({
      type: "telemetry.drop",
      ts: 1.0,
      category: "email",
      count: 1,
      source: "event",
      event_type: "tool.call",
    });
    expect(parsed.success).toBe(true);
  });

  it("accepts a trajectory drop that names only the source", () => {
    const parsed = TelemetryEvent.safeParse({
      type: "telemetry.drop",
      ts: 1.0,
      category: "email",
      count: 1,
      source: "trajectory",
    });
    expect(parsed.success).toBe(true);
  });

  it("rejects a drop source or discarded type outside the closed sets", () => {
    expect(
      TelemetryEvent.safeParse({
        type: "telemetry.drop",
        ts: 1.0,
        category: "email",
        count: 1,
        source: "https://example.com",
      }).success,
    ).toBe(false);
    expect(
      TelemetryEvent.safeParse({
        type: "telemetry.drop",
        ts: 1.0,
        category: "email",
        count: 1,
        source: "event",
        event_type: "ops@example.com",
      }).success,
    ).toBe(false);
  });
});

describe("schema 1.0 compatibility while upgrading validation", () => {
  it("keeps legacy canonical hexadecimal install identifiers", () => {
    expect(TelemetryBatch.safeParse({ ...VALID, install_id: "11111111-1111-1111-1111-111111111111" }).success).toBe(true);
    expect(TelemetryBatch.safeParse({ ...VALID, install_id: "not-an-id" }).success).toBe(false);
  });

  it("preserves the UTF-16 text and session identifier ceilings", () => {
    const event = { type: "trajectory.step", ts: 1, role: "agent", text: "🙂".repeat(8000), session_id: "🙂".repeat(32) };
    expect(TelemetryEvent.safeParse(event).success).toBe(true);
    expect(TelemetryEvent.safeParse({ ...event, text: event.text + "🙂" }).success).toBe(false);
    expect(TelemetryEvent.safeParse({ ...event, session_id: event.session_id + "🙂" }).success).toBe(false);
  });

  it("retains finite nonnegative integer wire values and rejects fractions", () => {
    const event = { type: "llm.call", ts: 1, tokens: 9007199254740992 };
    expect(TelemetryEvent.safeParse(event).success).toBe(true);
    expect(TelemetryEvent.safeParse({ ...event, tokens: 1.5 }).success).toBe(false);
    expect(TelemetryEvent.safeParse({ ...event, tokens: -1 }).success).toBe(false);
    expect(TelemetryEvent.safeParse({ ...event, tokens: Infinity }).success).toBe(false);
  });
});
