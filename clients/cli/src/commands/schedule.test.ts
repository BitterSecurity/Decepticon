import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { schedule } from "./schedule.js";
import type { CommandContext } from "./types.js";

function ctxWith(messages: string[]): CommandContext {
  return { addSystemEvent: (message) => { messages.push(message); }, clearEvents: () => {}, submit: () => {}, resume: () => {}, exit: () => {} };
}

describe("/schedule", () => {
  beforeEach(() => {
    vi.stubEnv("DECEPTICON_API_URL", "http://langgraph.local:2024");
  });
  afterEach(() => {
    vi.unstubAllEnvs();
    vi.unstubAllGlobals();
  });

  it("lists only schedules tagged by the engagement scheduler", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => Response.json([taggedScheduleFixture(), untaggedCron()])));
    const messages: string[] = [];
    await schedule.execute("list", ctxWith(messages));
    expect(messages[0]).toContain("Engagement schedules (1)");
    expect(messages[0]).toContain("cron-123");
    expect(messages[0]).toContain("reassess");
    expect(messages[0]).toContain("engagement: acme");
  });

  it("points at the CLI when the server has no schedules", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => Response.json([])));
    const messages: string[] = [];
    await schedule.execute("", ctxWith(messages));
    expect(messages[0]).toContain("No Decepticon schedules");
    expect(messages[0]).toContain("decepticon-cli schedule create");
  });

  it("surfaces search failures instead of throwing", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("nope", { status: 500 })));
    const messages: string[] = [];
    await schedule.execute("list", ctxWith(messages));
    expect(messages[0]).toMatch(/Could not list schedules/);
  });

  it("deletes by explicit id", async () => {
    const fetchMock = vi.fn(async (_url: string | URL | Request, init?: RequestInit) => {
      if (init?.method === "DELETE") return new Response(null, { status: 200 });
      throw new Error("unexpected call");
    });
    vi.stubGlobal("fetch", fetchMock);
    const messages: string[] = [];
    await schedule.execute("delete cron-123", ctxWith(messages));
    expect(messages[0]).toContain("deleted");
    expect(fetchMock).toHaveBeenCalledOnce();
  });

  it("prints the creation path without touching the server", async () => {
    const fetchMock = vi.fn(async () => {
      throw new Error("unexpected fetch");
    });
    vi.stubGlobal("fetch", fetchMock);
    const messages: string[] = [];
    await schedule.execute("create", ctxWith(messages));
    expect(messages[0]).toContain("decepticon-cli schedule create");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("requires an id for delete", async () => {
    const messages: string[] = [];
    await schedule.execute("delete", ctxWith(messages));
    expect(messages[0]).toMatch(/Usage/);
  });
});

function taggedScheduleFixture() {
  return {
    cron_id: "cron-123",
    schedule: "0 2 * * 1",
    assistant_id: "recon",
    next_run_date: "2026-12-21T02:00:00Z",
    thread_id: null,
    metadata: { decepticon_schedule: { mode: "reassess", engagement: "acme" } },
  };
}

function untaggedCron() {
  return { cron_id: "other", schedule: "* * * * *", metadata: {} };
}
