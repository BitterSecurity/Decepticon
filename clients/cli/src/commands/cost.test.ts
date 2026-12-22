import { describe, expect, it } from "vitest";
import cost, {
  buildCostReport,
  createTokenUsageAccumulator,
  loadPriceTable,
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

function contextEvents(args: string, summary: TokenUsageSummary | null): string[] {
  const events: string[] = [];
  const ctx: CommandContext = {
    addSystemEvent: (text) => events.push(text),
    clearEvents() {},
    submit() {},
    resume() {},
    exit() {},
    costUsage: summary,
  };
  void cost.execute(args, ctx);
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
      { model: "anthropic/claude-sonnet-5", promptTokens: 130, completionTokens: 25, totalTokens: 155 },
      { model: "openai/gpt-5.4-mini", promptTokens: 50, completionTokens: 10, totalTokens: 60 },
    ]);
    expect(summary.promptTokens).toBe(180);
    expect(summary.completionTokens).toBe(35);
    expect(summary.totalTokens).toBe(215);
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
  it("prices catalog models and marks other models unpriced", () => {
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
    const prices = loadPriceTable();
    const report = buildCostReport(snapshotTokenUsage(acc), prices);

    const priced = report.models.find((m) => m.model === "anthropic/claude-sonnet-5");
    const unpriced = report.models.find((m) => m.model === "vendor/unlisted-model");
    expect(priced?.priced).toBe(true);
    expect(priced?.estimatedUsd).toBeCloseTo(100 * 2e-6 + 20 * 1e-5, 10);
    expect(unpriced?.priced).toBe(false);
    expect(unpriced?.estimatedUsd).toBeNull();
    expect(report.totals.unpricedModels).toEqual(["vendor/unlisted-model"]);
    expect(report.totals.estimatedUsd).toBeCloseTo(100 * 2e-6 + 20 * 1e-5, 10);

    const text = renderCostReport(snapshotTokenUsage(acc), prices);
    expect(text).toContain("anthropic/claude-sonnet-5");
    expect(text).toContain("estimated $0.000400");
    expect(text).toContain("vendor/unlisted-model");
    expect(text).toContain("unpriced");
    expect(text).toContain("1 unpriced model excluded");
  });

  it("reports no usage for an empty session", () => {
    expect(renderCostReport(null)).toBe("No token usage recorded in this session.");
  });

  it("shows usage and JSON totals through the slash command", () => {
    const summary = usageSummary();
    const text = contextEvents("", summary);
    expect(text[0]).toContain("anthropic/claude-sonnet-5");
    expect(text[0]).toContain("120 tokens");

    const json = contextEvents("--json", summary);
    const parsed = JSON.parse(json[0]!) as ReturnType<typeof buildCostReport>;
    expect(parsed.totals.totalTokens).toBe(120);
    expect(parsed.totals.estimatedUsd).toBeCloseTo(100 * 2e-6 + 20 * 1e-5, 10);
    expect(parsed.models[0]?.model).toBe("anthropic/claude-sonnet-5");

    expect(contextEvents("--bogus", summary)[0]).toBe("Usage: /cost [--json]");
    expect(contextEvents("", null)[0]).toBe("No token usage recorded in this session.");
  });
});
