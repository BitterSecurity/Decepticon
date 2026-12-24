/**
 * /cost — per-session token usage and estimated spend report.
 *
 * Tokens come from the ``token_usage`` metadata on AI messages streamed by
 * the runtime. Per-token prices come from the reviewed repository catalog
 * (``model-catalog/catalog.json``). A model with no catalog entry is shown
 * as ``unpriced``; the report never invents a price.
 *
 * Usage:
 *   /cost          Human-readable per-model and total report
 *   /cost --json   Machine-readable totals for scripting
 */

import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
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
}

export interface TokenUsageAccumulator {
  readonly seenMessageIds: Set<string>;
  readonly byModel: Map<string, ModelTokenCounts>;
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

export interface ModelPrice {
  readonly inputPerToken: number;
  readonly outputPerToken: number;
  readonly cacheReadPerToken?: number;
  readonly cacheCreationPerToken?: number;
}

export type PriceTable = ReadonlyMap<string, ModelPrice>;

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
    readonly estimatedUsd: number;
    readonly unpricedModels: readonly string[];
  };
}

function tokenCount(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? Math.trunc(value)
    : 0;
}

export function createTokenUsageAccumulator(): TokenUsageAccumulator {
  return { seenMessageIds: new Set<string>(), byModel: new Map<string, ModelTokenCounts>() };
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
    promptTokens: 0, completionTokens: 0, totalTokens: 0, cacheReadTokens: 0, cacheCreationTokens: 0,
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

function findCatalogPath(): string | null {
  const candidates: string[] = [];
  const addCandidates = (start: string): void => {
    let dir = resolve(start);
    for (let depth = 0; depth < 8; depth++) {
      candidates.push(join(dir, "model-catalog", "catalog.json"));
      const parent = dirname(dir);
      if (parent === dir) break;
      dir = parent;
    }
  };
  addCandidates(process.cwd());
  try {
    addCandidates(dirname(fileURLToPath(import.meta.url)));
  } catch {
    // import.meta.url unavailable in a bundled runtime; cwd lookup still runs.
  }
  return candidates.find((path) => existsSync(path)) ?? null;
}

/** Catalog rates arrive as numbers or numeric strings (e.g. "3e-7"); normalize both. */
function numericRate(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) return value;
  if (typeof value === "string" && value.trim()) {
    const parsed = Number(value.trim());
    if (Number.isFinite(parsed) && parsed >= 0) return parsed;
  }
  return null;
}

let cachedPriceTable: PriceTable | null = null;

/** Load per-token prices from the model catalog. Missing entries stay unpriced. */
export function loadPriceTable(catalogPath?: string): PriceTable {
  if (!catalogPath && cachedPriceTable) return cachedPriceTable;
  const path = catalogPath ?? findCatalogPath();
  if (!path) {
    const empty: PriceTable = new Map<string, ModelPrice>();
    if (!catalogPath) cachedPriceTable = empty;
    return empty;
  }
  const table = new Map<string, ModelPrice>();
  try {
    const parsed: unknown = JSON.parse(readFileSync(path, "utf-8"));
    const models = parsed && typeof parsed === "object" && "models" in parsed
      ? (parsed as { models?: unknown }).models
      : undefined;
    if (Array.isArray(models)) {
      for (const item of models) {
        if (!item || typeof item !== "object") continue;
        const id = (item as { id?: unknown }).id;
        const info = (item as { info?: unknown }).info;
        if (typeof id !== "string" || !info || typeof info !== "object") continue;
        const record = info as Record<string, unknown>;
        const input = numericRate(record.input_cost_per_token);
        const output = numericRate(record.output_cost_per_token);
        if (input !== null && output !== null) {
          const cacheRead = numericRate(record.cache_read_input_token_cost);
          const cacheCreation = numericRate(record.cache_creation_input_token_cost);
          table.set(id, {
            inputPerToken: input,
            outputPerToken: output,
            ...(cacheRead !== null ? { cacheReadPerToken: cacheRead } : {}),
            ...(cacheCreation !== null ? { cacheCreationPerToken: cacheCreation } : {}),
          });
        }
      }
    }
  } catch {
    // An unreadable catalog means tokens are still reported, marked unpriced.
  }
  if (!catalogPath) cachedPriceTable = table;
  return table;
}

export function buildCostReport(
  summary: TokenUsageSummary | null | undefined,
  prices: PriceTable = loadPriceTable(),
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
    const price = prices.get(item.model);
    let estimatedUsd: number | null = null;
    if (price) {
      // Prompt totals include cache-read/creation tokens; price those at
      // their catalog cache rates (falling back to the input rate).
      const cacheRead = Math.min(item.cacheReadTokens ?? 0, item.promptTokens);
      const cacheCreation = Math.min(item.cacheCreationTokens ?? 0, Math.max(0, item.promptTokens - cacheRead));
      const plainPrompt = Math.max(0, item.promptTokens - cacheRead - cacheCreation);
      estimatedUsd = plainPrompt * price.inputPerToken
        + cacheRead * (price.cacheReadPerToken ?? price.inputPerToken)
        + cacheCreation * (price.cacheCreationPerToken ?? price.inputPerToken)
        + item.completionTokens * price.outputPerToken;
    }
    return { ...item, priced: price !== undefined, estimatedUsd };
  });
  const unpricedModels = models.filter((item) => !item.priced).map((item) => item.model);
  return {
    models,
    totals: {
      promptTokens: source.promptTokens,
      completionTokens: source.completionTokens,
      totalTokens: source.totalTokens,
      estimatedUsd: models.reduce((sum, item) => sum + (item.estimatedUsd ?? 0), 0),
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
  prices: PriceTable = loadPriceTable(),
): string {
  const report = buildCostReport(summary, prices);
  if (report.models.length === 0) return "No token usage recorded in this session.";
  const lines = ["Cost report (this session):"];
  for (const model of report.models) {
    const tokens = `${formatCount(model.promptTokens)} prompt + ${formatCount(model.completionTokens)} completion`
      + ` = ${formatCount(model.totalTokens)} tokens`;
    const cost = model.estimatedUsd === null
      ? "unpriced"
      : `estimated ${formatUsd(model.estimatedUsd)}`;
    lines.push(`  ${model.model}: ${tokens} · ${cost}`);
  }
  const { totals } = report;
  const unpriced = totals.unpricedModels.length > 0
    ? ` (${totals.unpricedModels.length} unpriced model${totals.unpricedModels.length === 1 ? "" : "s"} excluded)`
    : "";
  lines.push(
    `Total: ${formatCount(totals.promptTokens)} prompt + ${formatCount(totals.completionTokens)} completion`
    + ` = ${formatCount(totals.totalTokens)} tokens · estimated ${formatUsd(totals.estimatedUsd)}${unpriced}`,
  );
  lines.push("Note: counts parent-graph messages only; delegated subagent (task) usage is not included.");
  return lines.join("\n");
}

const cost: Command = {
  name: "cost",
  description: "Show session token usage and estimated cost",
  argumentHint: "[--json]",
  execute(args, context) {
    const trimmed = args.trim();
    if (trimmed && trimmed !== "--json") {
      context.addSystemEvent("Usage: /cost [--json]");
      return;
    }
    const summary = context.costUsage ?? null;
    if (trimmed === "--json") {
      context.addSystemEvent(JSON.stringify(buildCostReport(summary), null, 2));
      return;
    }
    context.addSystemEvent(renderCostReport(summary));
  },
};

export default cost;
