import type { Command } from "./types.js";

export interface ModelTokenCounts {
  readonly promptTokens: number; readonly completionTokens: number; readonly totalTokens: number;
  readonly cacheReadTokens: number; readonly cacheCreationTokens: number;
}

export interface ModelTokenUsage extends ModelTokenCounts {
  readonly model: string;
}

export interface TokenUsageSummary {
  readonly models: readonly ModelTokenUsage[];
  readonly promptTokens: number; readonly completionTokens: number; readonly totalTokens: number;
  readonly cacheReadTokens: number; readonly cacheCreationTokens: number;
  readonly spendWindowStartedAt?: string;
}

export interface TokenUsageAccumulator {
  readonly seenMessageIds: Set<string>;
  readonly byModel: Map<string, ModelTokenCounts>;
  readonly spendWindowStartedAt: string;
}

export interface TokenUsageEntry {
  readonly messageId?: string; readonly model?: string;
  readonly promptTokens?: number; readonly completionTokens?: number; readonly totalTokens?: number;
  readonly cacheReadTokens?: number; readonly cacheCreationTokens?: number;
}

export interface RecordTokenUsageResult {
  readonly summary: TokenUsageSummary;
  readonly added: boolean;
}

export type LiteLlmSpendByModel = ReadonlyMap<string, number>;

export interface CostReportModel extends ModelTokenUsage {
  readonly priced: boolean;
  readonly estimatedUsd: number | null;
}

export interface CostReport {
  readonly models: readonly CostReportModel[];
  readonly totals: {
    readonly promptTokens: number; readonly completionTokens: number; readonly totalTokens: number;
    readonly cacheReadTokens: number; readonly cacheCreationTokens: number;
    readonly estimatedUsd: number | null; readonly unpricedModels: readonly string[];
  };
}

function tokenCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : 0;
}
export function createTokenUsageAccumulator(startedAt?: string): TokenUsageAccumulator {
  const parsed = startedAt ? Date.parse(startedAt) : Number.NaN;
  return { seenMessageIds: new Set<string>(), byModel: new Map<string, ModelTokenCounts>(), spendWindowStartedAt: Number.isFinite(parsed) ? new Date(parsed).toISOString() : new Date().toISOString() };
}
export function snapshotTokenUsage(acc: TokenUsageAccumulator): TokenUsageSummary {
  const models = [...acc.byModel.entries()].sort(([l], [r]) => l.localeCompare(r)).map(([model, counts]) => ({ model, ...counts }));
  const sum = (key: keyof ModelTokenCounts) => models.reduce((total, item) => total + item[key], 0);
  return {
    models, promptTokens: sum("promptTokens"), completionTokens: sum("completionTokens"),
    totalTokens: sum("totalTokens"), cacheReadTokens: sum("cacheReadTokens"),
    cacheCreationTokens: sum("cacheCreationTokens"), spendWindowStartedAt: acc.spendWindowStartedAt,
  };
}

export function recordTokenUsage(acc: TokenUsageAccumulator, entry: TokenUsageEntry): RecordTokenUsageResult {
  const messageId = typeof entry.messageId === "string" && entry.messageId.trim() ? entry.messageId.trim() : null;
  if (messageId && acc.seenMessageIds.has(messageId)) return { summary: snapshotTokenUsage(acc), added: false };
  if (messageId) acc.seenMessageIds.add(messageId);
  const promptTokens = tokenCount(entry.promptTokens);
  const completionTokens = tokenCount(entry.completionTokens);
  const explicitTotal = tokenCount(entry.totalTokens);
  const totalTokens = explicitTotal > 0 ? explicitTotal : promptTokens + completionTokens;
  const model = typeof entry.model === "string" && entry.model.trim() ? entry.model.trim() : "unknown";
  const current = acc.byModel.get(model) ?? { promptTokens: 0, completionTokens: 0, totalTokens: 0, cacheReadTokens: 0, cacheCreationTokens: 0 };
  acc.byModel.set(model, {
    promptTokens: current.promptTokens + promptTokens, completionTokens: current.completionTokens + completionTokens,
    totalTokens: current.totalTokens + totalTokens, cacheReadTokens: current.cacheReadTokens + tokenCount(entry.cacheReadTokens),
    cacheCreationTokens: current.cacheCreationTokens + tokenCount(entry.cacheCreationTokens) });
  return { summary: snapshotTokenUsage(acc), added: true };
}
function spendRowSessionId(row: Record<string, unknown>): string | null {
  const meta = row.metadata && typeof row.metadata === "object" ? row.metadata as Record<string, unknown> : {};
  const id = row.session_id ?? row.sessionId ?? meta.session_id ?? meta.sessionId;
  return typeof id === "string" && id.trim() ? id.trim() : null;
}
export async function fetchLiteLlmSpend(env: Record<string, string | undefined>, startIso: string, endIso: string, sessionId?: string | null): Promise<LiteLlmSpendByModel | null> {
  const key = env.LITELLM_MASTER_KEY?.trim();
  if (!key) return null;
  // Spend rows are attributed by LiteLLM session id (the CLI thread id). Without one, report unknown.
  const session = sessionId?.trim();
  if (!session) return null;
  const base = (env.DECEPTICON_LITELLM_URL || env.DECEPTICON_LLM__PROXY_URL
    || `http://127.0.0.1:${env.LITELLM_PORT || "4000"}`).replace(/\/$/, "");
  try {
    // LiteLLM /spend/logs parses YYYY-MM-DD only; end_date is midnight, so the exclusive end day is the next UTC date.
    const startDay = startIso.slice(0, 10);
    const endExclusive = new Date(`${endIso.slice(0, 10)}T00:00:00.000Z`);
    endExclusive.setUTCDate(endExclusive.getUTCDate() + 1);
    const endDay = endExclusive.toISOString().slice(0, 10);
    const response = await fetch(
      `${base}/spend/logs?start_date=${startDay}&end_date=${endDay}&summarize=false`,
      { headers: { Authorization: `Bearer ${key}` }, signal: AbortSignal.timeout(5_000) },
    );
    if (!response.ok) return null;
    const rows: unknown = await response.json();
    if (!Array.isArray(rows)) return null;
    const startMs = Date.parse(startIso);
    const endMs = Date.parse(endIso);
    const spend = new Map<string, number>();
    for (const row of rows) {
      if (!row || typeof row !== "object") continue;
      const model = (row as { model?: unknown }).model;
      const value = (row as { spend?: unknown }).spend;
      const started = Date.parse(String((row as { startTime?: unknown }).startTime ?? ""));
      if (typeof model !== "string" || typeof value !== "number" || !Number.isFinite(value) || value < 0) continue;
      if (spendRowSessionId(row as Record<string, unknown>) !== session) continue;
      if (!Number.isFinite(started) || started < startMs || started > endMs) continue;
      spend.set(model, (spend.get(model) ?? 0) + value);
    }
    return spend;
  } catch {
    return null;
  }
}
function normalizeModelName(model: string): string {
  const trimmed = model.trim().toLowerCase();
  const slash = trimmed.lastIndexOf("/");
  return slash >= 0 ? trimmed.slice(slash + 1) : trimmed;
}
export function buildCostReport(summary: TokenUsageSummary | null | undefined, spendByModel: LiteLlmSpendByModel | null = null): CostReport {
  const source = summary ?? { models: [], promptTokens: 0, completionTokens: 0, totalTokens: 0, cacheReadTokens: 0, cacheCreationTokens: 0 };
  // LiteLLM may record the resolved provider model where messages carry the prefixed name; exact keys win.
  const spendByNormalized = new Map<string, number>();
  if (spendByModel) for (const [model, value] of spendByModel) { const n = normalizeModelName(model); spendByNormalized.set(n, (spendByNormalized.get(n) ?? 0) + value); }
  const models: CostReportModel[] = source.models.map((item) => {
    const estimatedUsd = spendByModel?.get(item.model)
      ?? spendByNormalized.get(normalizeModelName(item.model)) ?? null;
    return { ...item, priced: estimatedUsd !== null, estimatedUsd };
  });
  const unpricedModels = models.filter((item) => !item.priced).map((item) => item.model);
  const pricedModels = models.filter((item) => item.estimatedUsd !== null);
  return {
    models,
    totals: {
      promptTokens: source.promptTokens, completionTokens: source.completionTokens,
      totalTokens: source.totalTokens, cacheReadTokens: source.cacheReadTokens ?? 0,
      cacheCreationTokens: source.cacheCreationTokens ?? 0,
      estimatedUsd: spendByModel === null || pricedModels.length === 0
        ? null : pricedModels.reduce((sum, item) => sum + (item.estimatedUsd ?? 0), 0),
      unpricedModels,
    },
  };
}

function formatUsd(value: number): string { return `$${value.toFixed(6)}`; }
function formatCount(value: number): string { return value.toLocaleString("en-US"); }
function cacheNote(read: number, created: number): string {
  return read > 0 || created > 0 ? ` (cache read ${formatCount(read)}, cache creation ${formatCount(created)})` : "";
}
export function renderCostReport(summary: TokenUsageSummary | null | undefined, spendByModel: LiteLlmSpendByModel | null = null): string {
  const report = buildCostReport(summary, spendByModel);
  if (report.models.length === 0) return "No token usage recorded in this session.";
  const lines = ["Cost report (this session):"];
  for (const model of report.models) {
    const tokens = `${formatCount(model.promptTokens)} prompt + ${formatCount(model.completionTokens)} completion`
      + ` = ${formatCount(model.totalTokens)} tokens${cacheNote(model.cacheReadTokens, model.cacheCreationTokens)}`;
    const cost = model.estimatedUsd === null ? "unknown" : `estimated ${formatUsd(model.estimatedUsd)}`;
    lines.push(`  ${model.model}: ${tokens} · ${cost}`);
  }
  const { totals } = report;
  const unpriced = totals.unpricedModels.length > 0
    ? ` (${totals.unpricedModels.length} model${totals.unpricedModels.length === 1 ? "" : "s"} with unknown spend excluded)`
    : "";
  const totalCost = totals.estimatedUsd === null ? "estimated unknown" : `estimated ${formatUsd(totals.estimatedUsd)}`;
  lines.push(
    `Total: ${formatCount(totals.promptTokens)} prompt + ${formatCount(totals.completionTokens)} completion`
    + ` = ${formatCount(totals.totalTokens)} tokens${cacheNote(totals.cacheReadTokens, totals.cacheCreationTokens)} · ${totalCost}${unpriced}`,
  );
  lines.push("Note: counts parent-graph messages only; delegated subagent (task) usage is not included.");
  lines.push("Spend is attributed by LiteLLM session id (this thread); rows without it are excluded.");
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
    const startIso = summary.spendWindowStartedAt ?? new Date(0).toISOString();
    const spend = await fetchLiteLlmSpend(process.env, startIso, new Date().toISOString(), context.costThreadId);
    if (trimmed === "--json") {
      context.addSystemEvent(JSON.stringify(buildCostReport(summary, spend), null, 2));
      return;
    }
    context.addSystemEvent(renderCostReport(summary, spend));
  },
};

export default cost;
