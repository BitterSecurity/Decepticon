/**
 * /cost — per-session token usage and estimated spend report.
 *
 * Token counts come from the ``token_usage`` metadata on AI messages
 * streamed by the runtime. Spend comes from the LiteLLM proxy's
 * ``/spend/logs`` API (the source of truth for what was billed), not from
 * a bundled price-table estimate. When LiteLLM spend is unavailable or a
 * model has no spend rows, its cost is shown as ``unknown`` — never $0.
 *
 * Usage:
 *   /cost          Human-readable per-model and total report
 *   /cost --json   Machine-readable totals for scripting
 */

import type { Command } from "./types.js";

export interface ModelTokenCounts {
  readonly promptTokens: number;
  readonly completionTokens: number;
  readonly totalTokens: number;
  readonly cacheReadTokens: number;
  readonly cacheCreationTokens: number;
}

export interface ModelTokenUsage extends ModelTokenCounts {
  readonly model: string;
}

export interface TokenUsageSummary {
  readonly models: readonly ModelTokenUsage[];
  readonly promptTokens: number;
  readonly completionTokens: number;
  readonly totalTokens: number;
  readonly cacheReadTokens: number;
  readonly cacheCreationTokens: number;
  /** ISO timestamp of the first recorded message (LiteLLM spend window start). */
  readonly startedAt?: string;
}

export interface TokenUsageAccumulator {
  readonly seenMessageIds: Set<string>;
  readonly byModel: Map<string, ModelTokenCounts>;
  readonly startedAt: string;
}

export interface TokenUsageEntry {
  readonly messageId?: string;
  readonly model?: string;
  readonly promptTokens?: number;
  readonly completionTokens?: number;
  readonly totalTokens?: number;
  readonly cacheReadTokens?: number;
  readonly cacheCreationTokens?: number;
}

export interface RecordTokenUsageResult {
  readonly summary: TokenUsageSummary;
  readonly added: boolean;
}

/** Per-model USD spend as recorded by LiteLLM (source of truth). */
export type LiteLlmSpendByModel = ReadonlyMap<string, number>;

export interface CostReportModel extends ModelTokenUsage {
  readonly priced: boolean;
  readonly estimatedUsd: number | null;
}

export interface CostReport {
  readonly models: readonly CostReportModel[];
  readonly totals: {
    readonly promptTokens: number;
    readonly completionTokens: number;
    readonly totalTokens: number;
    readonly cacheReadTokens: number;
    readonly cacheCreationTokens: number;
    readonly estimatedUsd: number | null;
    readonly unpricedModels: readonly string[];
  };
}

function tokenCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? Math.trunc(value)
    : 0;
}

export function createTokenUsageAccumulator(): TokenUsageAccumulator {
  return {
    seenMessageIds: new Set<string>(),
    byModel: new Map<string, ModelTokenCounts>(),
    startedAt: new Date().toISOString(),
  };
}

/** Return a sorted, immutable snapshot of the accumulator. */
export function snapshotTokenUsage(acc: TokenUsageAccumulator): TokenUsageSummary {
  const models = [...acc.byModel.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([model, counts]) => ({ model, ...counts }));
  return {
    models,
    promptTokens: models.reduce((sum, item) => sum + item.promptTokens, 0),
    completionTokens: models.reduce((sum, item) => sum + item.completionTokens, 0),
    totalTokens: models.reduce((sum, item) => sum + item.totalTokens, 0),
    cacheReadTokens: models.reduce((sum, item) => sum + item.cacheReadTokens, 0),
    cacheCreationTokens: models.reduce((sum, item) => sum + item.cacheCreationTokens, 0),
    startedAt: acc.startedAt,
  };
}

/**
 * Add one AI message's token usage. A message id already in the accumulator
 * is ignored, so replayed snapshots and stream reconnects count once.
 */
export function recordTokenUsage(
  acc: TokenUsageAccumulator,
  entry: TokenUsageEntry,
): RecordTokenUsageResult {
  const messageId = typeof entry.messageId === "string" && entry.messageId.trim()
    ? entry.messageId.trim()
    : null;
  if (messageId && acc.seenMessageIds.has(messageId)) {
    return { summary: snapshotTokenUsage(acc), added: false };
  }
  if (messageId) acc.seenMessageIds.add(messageId);

  const promptTokens = tokenCount(entry.promptTokens);
  const completionTokens = tokenCount(entry.completionTokens);
  const explicitTotal = tokenCount(entry.totalTokens);
  const totalTokens = explicitTotal > 0 ? explicitTotal : promptTokens + completionTokens;
  const model = typeof entry.model === "string" && entry.model.trim()
    ? entry.model.trim()
    : "unknown";
  const current = acc.byModel.get(model) ?? {
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cacheReadTokens: 0,
    cacheCreationTokens: 0,
  };
  acc.byModel.set(model, {
    promptTokens: current.promptTokens + promptTokens,
    completionTokens: current.completionTokens + completionTokens,
    totalTokens: current.totalTokens + totalTokens,
    cacheReadTokens: current.cacheReadTokens + tokenCount(entry.cacheReadTokens),
    cacheCreationTokens: current.cacheCreationTokens + tokenCount(entry.cacheCreationTokens),
  });
  return { summary: snapshotTokenUsage(acc), added: true };
}

/**
 * Fetch per-model spend from LiteLLM ``/spend/logs`` for a time window.
 * Returns ``null`` when spend is unavailable (no master key, proxy
 * unreachable, non-200, malformed payload) — callers render that as
 * "unknown", never as $0.
 */
export async function fetchLiteLlmSpend(
  env: Record<string, string | undefined>,
  startIso: string,
  endIso: string,
): Promise<LiteLlmSpendByModel | null> {
  const key = env.LITELLM_MASTER_KEY?.trim();
  if (!key) return null;
  const base = (env.DECEPTICON_LITELLM_URL || env.DECEPTICON_LLM__PROXY_URL
    || `http://127.0.0.1:${env.LITELLM_PORT || "4000"}`).replace(/\/$/, "");
  try {
    const response = await fetch(
      `${base}/spend/logs?start_date=${encodeURIComponent(startIso)}&end_date=${encodeURIComponent(endIso)}`,
      { headers: { Authorization: `Bearer ${key}` }, signal: AbortSignal.timeout(5_000) },
    );
    if (!response.ok) return null;
    const rows: unknown = await response.json();
    if (!Array.isArray(rows)) return null;
    const spend = new Map<string, number>();
    for (const row of rows) {
      if (!row || typeof row !== "object") continue;
      const model = (row as { model?: unknown }).model;
      const value = (row as { spend?: unknown }).spend;
      if (typeof model !== "string" || typeof value !== "number" || !Number.isFinite(value) || value < 0) continue;
      spend.set(model, (spend.get(model) ?? 0) + value);
    }
    return spend;
  } catch {
    return null;
  }
}


export function buildCostReport(
  summary: TokenUsageSummary | null | undefined,
  spendByModel: LiteLlmSpendByModel | null = null,
): CostReport {
  const source = summary ?? {
    models: [],
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cacheReadTokens: 0,
    cacheCreationTokens: 0,
  };
  const models: CostReportModel[] = source.models.map((item) => {
    const estimatedUsd = spendByModel?.get(item.model) ?? null;
    return { ...item, priced: estimatedUsd !== null, estimatedUsd };
  });
  const unpricedModels = models.filter((item) => !item.priced).map((item) => item.model);
  const pricedModels = models.filter((item) => item.estimatedUsd !== null);
  return {
    models,
    totals: {
      promptTokens: source.promptTokens,
      completionTokens: source.completionTokens,
      totalTokens: source.totalTokens,
      cacheReadTokens: source.cacheReadTokens ?? 0,
      cacheCreationTokens: source.cacheCreationTokens ?? 0,
      // An empty spend map is not a $0 bill. If LiteLLM returned no matching
      // spend for the models used in this session, the total stays unknown.
      estimatedUsd: spendByModel === null || pricedModels.length === 0
        ? null
        : pricedModels.reduce((sum, item) => sum + (item.estimatedUsd ?? 0), 0),
      unpricedModels,
    },
  };
}

function formatUsd(value: number): string {
  return `$${value.toFixed(6)}`;
}

function formatCount(value: number): string {
  return value.toLocaleString("en-US");
}

export function renderCostReport(
  summary: TokenUsageSummary | null | undefined,
  spendByModel: LiteLlmSpendByModel | null = null,
): string {
  const report = buildCostReport(summary, spendByModel);
  if (report.models.length === 0) return "No token usage recorded in this session.";
  const lines = ["Cost report (this session):"];
  for (const model of report.models) {
    const cache = model.cacheReadTokens > 0 || model.cacheCreationTokens > 0
      ? ` (cache read ${formatCount(model.cacheReadTokens)}, cache creation ${formatCount(model.cacheCreationTokens)})`
      : "";
    const tokens = `${formatCount(model.promptTokens)} prompt + ${formatCount(model.completionTokens)} completion`
      + ` = ${formatCount(model.totalTokens)} tokens${cache}`;
    const cost = model.estimatedUsd === null
      ? "unknown"
      : `estimated ${formatUsd(model.estimatedUsd)}`;
    lines.push(`  ${model.model}: ${tokens} · ${cost}`);
  }
  const { totals } = report;
  const unpriced = totals.unpricedModels.length > 0
    ? ` (${totals.unpricedModels.length} model${totals.unpricedModels.length === 1 ? "" : "s"} with unknown spend excluded)`
    : "";
  const totalCost = totals.estimatedUsd === null ? "estimated unknown" : `estimated ${formatUsd(totals.estimatedUsd)}`;
  const totalCache = totals.cacheReadTokens > 0 || totals.cacheCreationTokens > 0
    ? ` (cache read ${formatCount(totals.cacheReadTokens)}, cache creation ${formatCount(totals.cacheCreationTokens)})`
    : "";
  lines.push(
    `Total: ${formatCount(totals.promptTokens)} prompt + ${formatCount(totals.completionTokens)} completion`
    + ` = ${formatCount(totals.totalTokens)} tokens${totalCache} · ${totalCost}${unpriced}`,
  );
  lines.push("Note: counts parent-graph messages only; delegated subagent (task) usage is not included.");
  return lines.join("\n");
}

const cost: Command = {
  name: "cost",
  description: "Show session token usage and estimated cost",
  argumentHint: "[--json]",
  async execute(args, context) {
    const trimmed = args.trim();
    if (trimmed && trimmed !== "--json") {
      context.addSystemEvent("Usage: /cost [--json]");
      return;
    }
    const summary = context.costUsage ?? null;
    if (!summary || summary.models.length === 0) {
      context.addSystemEvent("No token usage recorded in this session.");
      return;
    }
    const startIso = summary.startedAt ?? new Date(0).toISOString();
    const spend = await fetchLiteLlmSpend(process.env, startIso, new Date().toISOString());
    if (trimmed === "--json") {
      context.addSystemEvent(JSON.stringify(buildCostReport(summary, spend), null, 2));
      return;
    }
    context.addSystemEvent(renderCostReport(summary, spend));
  },
};

export default cost;
