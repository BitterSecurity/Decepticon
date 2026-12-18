/**
 * /schedule — surface the engagement-run automation inside the TUI.
 *
 * The automation itself already exists headlessly: the LangGraph server owns
 * the scheduler and `decepticon-cli schedule` creates/lists/deletes crons
 * tagged `metadata.decepticon_schedule`; `decepticon-cli
 * time-window-resume --watch` auto-resumes window-paused campaigns. This
 * command uses the same plain-HTTP pattern as the rest of the TUI
 * (assistantGraph.ts, roeValidation.ts): search the server's cron API for
 * tagged schedules, and delete by explicit id. Creation stays with the CLI
 * command (assistant choice + cron expression + prompt are CLI-flag shaped),
 * so /schedule create prints the exact command to run.
 */

import type { Command, CommandContext } from "./types.js";

const SCHEDULE_TAG_KEY = "decepticon_schedule";

function apiUrlBase(): string {
  return process.env.DECEPTICON_API_URL || "http://localhost:2024";
}

interface ScheduleRow {
  readonly cronId: string;
  readonly schedule: string;
  readonly mode: string;
  readonly engagement: string | null;
  readonly nextRunDate: string | null;
}

function taggedSchedule(cron: unknown): ScheduleRow | null {
  if (typeof cron !== "object" || cron === null) return null;
  const record = cron as Record<string, unknown>;
  const metadata = record.metadata;
  const tag =
    typeof metadata === "object" && metadata !== null && SCHEDULE_TAG_KEY in metadata
      ? (metadata as Record<string, unknown>)[SCHEDULE_TAG_KEY]
      : undefined;
  if (typeof tag !== "object" || tag === null) return null;
  const cronId = typeof record.cron_id === "string" ? record.cron_id : "";
  if (!cronId) return null;
  return {
    cronId,
    schedule: typeof record.schedule === "string" ? record.schedule : "",
    mode: "mode" in tag ? String(tag.mode) : "",
    engagement: "engagement" in tag && typeof tag.engagement === "string" ? tag.engagement : null,
    nextRunDate: typeof record.next_run_date === "string" ? record.next_run_date : null,
  };
}

async function fetchSchedules(): Promise<ScheduleRow[]> {
  const base = apiUrlBase();
  const schedules: ScheduleRow[] = [];
  for (let offset = 0; offset < 10_000; offset += 100) {
    const response = await fetch(`${base}/crons/search`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ limit: 100, offset }),
      signal: AbortSignal.timeout(10_000),
    });
    if (!response.ok) throw new Error(`schedule search failed (${response.status})`);
    const page: unknown = await response.json();
    if (!Array.isArray(page)) throw new Error("schedule search returned no list");
    for (const cron of page) {
      const parsed = taggedSchedule(cron);
      if (parsed) schedules.push(parsed);
    }
    if (page.length < 100) return schedules;
  }
  return schedules;
}

function renderLine(row: ScheduleRow): string {
  return [
    row.cronId,
    row.schedule,
    row.mode,
    row.engagement ? `engagement: ${row.engagement}` : "",
    row.nextRunDate ? `next: ${row.nextRunDate}` : "",
  ]
    .filter(Boolean)
    .join(" · ");
}

async function scheduleList(context: CommandContext): Promise<void> {
  try {
    const schedules = await fetchSchedules();
    if (!schedules.length) {
      context.addSystemEvent(
        [
          "No Decepticon schedules on this server.",
          "Create one from the host:",
          "  decepticon-cli schedule create --assistant recon --schedule '0 2 * * 1' --prompt 'Re-run recon on the engagement targets' --mode reassess",
          "Modes: reassess = fresh thread each run; campaign = continues one thread.",
        ].join("\n"),
      );
      return;
    }
    context.addSystemEvent(
      [
        `Engagement schedules (${schedules.length}):`,
        ...schedules.map(renderLine),
        "Delete with /schedule delete <cron-id> or decepticon-cli schedule delete <cron-id>.",
      ].join("\n"),
    );
  } catch (error) {
    context.addSystemEvent(`Could not list schedules: ${error instanceof Error ? error.message : String(error)}`);
  }
}

async function scheduleDelete(cronId: string, context: CommandContext): Promise<void> {
  try {
    const response = await fetch(`${apiUrlBase()}/crons/${encodeURIComponent(cronId)}`, {
      method: "DELETE",
      signal: AbortSignal.timeout(10_000),
    });
    if (response.ok) {
      context.addSystemEvent(`Schedule ${cronId} deleted.`);
      return;
    }
    context.addSystemEvent(`Could not delete ${cronId} (status ${response.status}).`);
  } catch (error) {
    context.addSystemEvent(`Could not delete ${cronId}: ${error instanceof Error ? error.message : String(error)}`);
  }
}

const CREATE_HINT = [
  "Schedule creation runs from the host CLI (it owns the cron expression and assistant choice):",
  "  decepticon-cli schedule create --assistant <graph> --schedule '<cron>' --prompt '<task>'",
  "    --mode reassess|campaign  --engagement <slug>  --workspace /workspace/<slug>",
  "    --multitask reject|enqueue|interrupt|rollback  --end-time <iso>",
  "List here with /schedule list; pause-resume automation: decepticon-cli time-window-resume --watch.",
].join("\n");

export const schedule: Command = {
  name: "schedule",
  description: "List, delete or create (via CLI) scheduled engagement runs",
  argumentHint: "[list | delete <cron-id> | create]",
  complete: (args) => (args.includes(" ") ? [] : ["list", "delete", "create"].filter((choice) => choice.startsWith(args))),
  async execute(args, context) {
    const [verb, ...rest] = args.trim().split(/\s+/).filter(Boolean);
    if (!verb || verb === "list") {
      await scheduleList(context);
      return;
    }
    if (verb === "create") {
      context.addSystemEvent(CREATE_HINT);
      return;
    }
    if (verb === "delete") {
      const cronId = rest[0];
      if (!cronId) {
        context.addSystemEvent("Usage: /schedule delete <cron-id> (copy the id from /schedule list).");
        return;
      }
      await scheduleDelete(cronId, context);
      return;
    }
    context.addSystemEvent(`Unknown /schedule verb '${verb}'. Usage: list | delete <cron-id> | create.`);
  },
};
