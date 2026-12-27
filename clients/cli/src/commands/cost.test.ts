import { describe, expect, it, vi } from "vitest";
import cost, {
  buildCostReport,
  createTokenUsageAccumulator,
  fetchLiteLlmSpend,
  recordTokenUsage,
  renderCostReport,
  snapshotTokenUsage,
  type TokenUsageSummary,
} from "./cost.js";
import type { CommandContext } from "./types.js";

function usageSummary(): TokenUsageSummary {
  const acc = createTokenUsageAccumulator();
  recordTokenUsage(acc, {
    messageId: "msg-1",
    model: "anthropic/claude-sonnet-5",
    promptTokens: 100,
    completionTokens: 20,
    totalTokens: 120,
  });
  return snapshotTokenUsage(acc);
}

async function contextEvents(args: string, summary: TokenUsageSummary | null): Promise<string[]> {
  const events: string[] = [];
  const ctx: CommandContext = {
    addSystemEvent: (text) => events.push(text),
    clearEvents() {},
    submit() {},
    resume() {},
    exit() {},
    costUsage: summary,
    costThreadId: "thread-1",
  };
  await cost.execute(args, ctx);
  return events;
}

describe("token usage accumulator", () => {
  it("totals tokens per model", () => {
    const acc = createTokenUsageAccumulator();
    recordTokenUsage(acc, {
      messageId: "m1",
      model: "anthropic/claude-sonnet-5",
      promptTokens: 100,
      completionTokens: 20,
      totalTokens: 120,
    });
    recordTokenUsage(acc, {
      messageId: "m2",
      model: "openai/gpt-5.4-mini",
      promptTokens: 50,
      completionTokens: 10,
      totalTokens: 60,
    });
    recordTokenUsage(acc, {
      messageId: "m3",
      model: "anthropic/claude-sonnet-5",
      promptTokens: 30,
      completionTokens: 5,
      totalTokens: 35,
    });

    const summary = snapshotTokenUsage(acc);
    expect(summary.models).toEqual([
      { model: "anthropic/claude-sonnet-5", promptTokens: 130, completionTokens: 25, totalTokens: 155, cacheReadTokens: 0, cacheCreationTokens: 0 },
      { model: "openai/gpt-5.4-mini", promptTokens: 50, completionTokens: 10, totalTokens: 60, cacheReadTokens: 0, cacheCreationTokens: 0 },
    ]);
    expect(summary.promptTokens).toBe(180);
    expect(summary.completionTokens).toBe(35);
    expect(summary.totalTokens).toBe(215);
    expect(summary.cacheReadTokens).toBe(0);
    expect(summary.cacheCreationTokens).toBe(0);
  });

  it("keeps cache-read and cache-creation counts from the usage payload", () => {
    const acc = createTokenUsageAccumulator();
    recordTokenUsage(acc, {
      messageId: "cached",
      model: "anthropic/claude-sonnet-5",
      promptTokens: 100,
      completionTokens: 20,
      totalTokens: 120,
      cacheReadTokens: 40,
      cacheCreationTokens: 10,
    });
    const summary = snapshotTokenUsage(acc);
    expect(summary.cacheReadTokens).toBe(40);
    expect(summary.cacheCreationTokens).toBe(10);
    const text = renderCostReport(summary, new Map([["anthropic/claude-sonnet-5", 0.01]]));
    expect(text).toContain("cache read 40, cache creation 10");
    expect(text).toContain("estimated $0.010000");
  });

  it("counts a replayed message id once", () => {
    const acc = createTokenUsageAccumulator();
    const entry = {
      messageId: "ai-1",
      model: "anthropic/claude-sonnet-5",
      promptTokens: 120,
      completionTokens: 5,
      totalTokens: 125,
    };
    expect(recordTokenUsage(acc, entry).added).toBe(true);
    expect(recordTokenUsage(acc, entry).added).toBe(false);
    expect(recordTokenUsage(acc, entry).added).toBe(false);

    const summary = snapshotTokenUsage(acc);
    expect(summary.totalTokens).toBe(125);
    expect(summary.promptTokens).toBe(120);
    expect(summary.completionTokens).toBe(5);
  });

  it("attributes missing model names to unknown", () => {
    const acc = createTokenUsageAccumulator();
    recordTokenUsage(acc, { messageId: "x", promptTokens: 5, completionTokens: 1 });
    expect(snapshotTokenUsage(acc).models[0]?.model).toBe("unknown");
  });
});

describe("cost report", () => {
  it("uses LiteLLM spend per model and marks missing spend unknown", () => {
    const acc = createTokenUsageAccumulator();
    recordTokenUsage(acc, {
      messageId: "m1",
      model: "anthropic/claude-sonnet-5",
      promptTokens: 100,
      completionTokens: 20,
      totalTokens: 120,
    });
    recordTokenUsage(acc, {
      messageId: "m2",
      model: "vendor/unlisted-model",
      promptTokens: 10,
      completionTokens: 2,
      totalTokens: 12,
    });
    const spend = new Map([["anthropic/claude-sonnet-5", 0.0004]]);
    const report = buildCostReport(snapshotTokenUsage(acc), spend);

    const priced = report.models.find((m) => m.model === "anthropic/claude-sonnet-5");
    const unpriced = report.models.find((m) => m.model === "vendor/unlisted-model");
    expect(priced?.priced).toBe(true);
    expect(priced?.estimatedUsd).toBeCloseTo(0.0004, 10);
    expect(unpriced?.priced).toBe(false);
    expect(unpriced?.estimatedUsd).toBeNull();
    expect(report.totals.unpricedModels).toEqual(["vendor/unlisted-model"]);
    expect(report.totals.estimatedUsd).toBeCloseTo(0.0004, 10);

    const text = renderCostReport(snapshotTokenUsage(acc), spend);
    expect(text).toContain("anthropic/claude-sonnet-5");
    expect(text).toContain("estimated $0.000400");
    expect(text).toContain("vendor/unlisted-model");
    expect(text).toContain("unknown");
    expect(text).toContain("1 model with unknown spend excluded");
  });

  it("shows unknown (never $0) when LiteLLM spend is unavailable", () => {
    const report = buildCostReport(usageSummary(), null);
    expect(report.totals.estimatedUsd).toBeNull();
    const text = renderCostReport(usageSummary(), null);
    expect(text).toContain("estimated unknown");
    expect(text).not.toContain("$0.000000");
  });

  it("shows unknown (never $0) when LiteLLM spend has no matching model rows", () => {
    const report = buildCostReport(usageSummary(), new Map());
    expect(report.models[0]?.estimatedUsd).toBeNull();
    expect(report.totals.estimatedUsd).toBeNull();
    const text = renderCostReport(usageSummary(), new Map());
    expect(text).toContain("unknown");
    expect(text).toContain("estimated unknown");
    expect(text).not.toContain("$0.000000");
  });

  it("fetches and aggregates LiteLLM spend logs", async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      json: async () => [
        { model: "anthropic/claude-sonnet-5", spend: 0.001, startTime: "2026-12-24T00:10:00.000Z", session_id: "thread-1" },
        { model: "anthropic/claude-sonnet-5", spend: 0.0025, startTime: "2026-12-24T00:20:00.000Z", metadata: { session_id: "thread-1" } },
        { model: "anthropic/claude-sonnet-5", spend: 0.5, startTime: "2026-12-24T00:15:00.000Z", session_id: "other-thread" },
        { model: "anthropic/claude-sonnet-5", spend: 0.25, startTime: "2026-12-24T00:16:00.000Z" },
        { model: "anthropic/claude-sonnet-5", spend: 0.5, startTime: "2026-12-23T23:00:00.000Z", session_id: "thread-1" },
        { model: "openai/gpt-5.4-mini", spend: "not-a-number", startTime: "2026-12-24T00:30:00.000Z", session_id: "thread-1" },
        { spend: 9, startTime: "2026-12-24T00:40:00.000Z", session_id: "thread-1" },
        { startTime: "2026-12-24", spend: 1, session_id: "thread-1", models: { "anthropic/claude-sonnet-5": 1 } },
      ],
    }));
    vi.stubGlobal("fetch", fetchMock);
    try {
      const spend = await fetchLiteLlmSpend(
        { LITELLM_MASTER_KEY: "k", DECEPTICON_LITELLM_URL: "http://litellm:4000" },
        "2026-12-24T00:00:00.000Z",
        "2026-12-24T01:00:00.000Z",
        "thread-1",
      );
      expect(spend?.get("anthropic/claude-sonnet-5")).toBeCloseTo(0.0035, 10);
      expect(spend?.size).toBe(1);
      const url = String(fetchMock.mock.calls[0]?.[0]);
      expect(url).toContain("/spend/logs?");
      expect(url).toContain("start_date=2026-12-24");
      expect(url).toContain("end_date=2026-12-25");
      expect(url).toContain("summarize=false");
      expect(url).not.toContain("T00:00:00");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("returns null when the LiteLLM master key is missing", async () => {
    await expect(fetchLiteLlmSpend({}, "a", "b", "thread-1")).resolves.toBeNull();
  });

  it("returns null when no session id is available to attribute spend", async () => {
    await expect(fetchLiteLlmSpend(
      { LITELLM_MASTER_KEY: "k" },
      "2026-12-24T00:00:00.000Z",
      "2026-12-24T01:00:00.000Z",
      null,
    )).resolves.toBeNull();
  });

  it("matches spend recorded under the resolved provider model name", () => {
    const report = buildCostReport(usageSummary(), new Map([["claude-sonnet-5", 0.0009]]));
    expect(report.models[0]?.model).toBe("anthropic/claude-sonnet-5");
    expect(report.models[0]?.estimatedUsd).toBeCloseTo(0.0009, 10);
    expect(report.totals.unpricedModels).toEqual([]);
  });

  it("states the delegated-subagent usage limitation", () => {
    const text = renderCostReport(usageSummary(), new Map());
    expect(text).toContain("delegated subagent");
  });

  it("reports no usage for an empty session", () => {
    expect(renderCostReport(null)).toBe("No token usage recorded in this session.");
  });

  it("shows usage and JSON totals through the slash command", async () => {
    vi.stubEnv("LITELLM_MASTER_KEY", "fixture-master-key");
    try {
      const summary = usageSummary();
      vi.stubGlobal("fetch", vi.fn(async () => ({
        ok: true,
        json: async () => [{
          model: "anthropic/claude-sonnet-5",
          spend: 0.0004,
          startTime: summary.spendWindowStartedAt,
          session_id: "thread-1",
        }],
      })));
      const text = await contextEvents("", summary);
      expect(text[0]).toContain("anthropic/claude-sonnet-5");
      expect(text[0]).toContain("120 tokens");
      expect(text[0]).toContain("estimated $0.000400");

      const json = await contextEvents("--json", summary);
      const parsed = JSON.parse(json[0]!) as ReturnType<typeof buildCostReport>;
      expect(parsed.totals.totalTokens).toBe(120);
      expect(parsed.totals.estimatedUsd).toBeCloseTo(0.0004, 10);
      expect(parsed.models[0]?.model).toBe("anthropic/claude-sonnet-5");

      expect((await contextEvents("--bogus", summary))[0]).toBe("Usage: /cost [--json]");
      expect((await contextEvents("", null))[0]).toBe("No token usage recorded in this session.");
    } finally {
      vi.unstubAllGlobals();
      vi.unstubAllEnvs();
    }
  });
});
