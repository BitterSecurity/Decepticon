import { afterEach, expect, it, vi } from "vitest";
import original, { type Env } from "../../src/index";
import { document, requests } from "./cases";
import ported from "./worker";

type Worker = typeof original;

afterEach(() => vi.unstubAllGlobals());

async function outcome(worker: Worker, init: RequestInit, env: Env, url: string) {
  const sent: unknown[] = [];
  vi.stubGlobal("fetch", async (address: string, request: RequestInit) => {
    sent.push([address, request]);
    return new Response("ok");
  });
  const reply = await worker.fetch(new Request(url, init), env);
  return { status: reply.status, type: reply.headers.get("content-type"), body: await reply.text(), sent };
}

const ENV: Env = { POSTHOG_KEY: "phc_test", POSTHOG_HOST: "https://ph.test//" };
const URL = "https://gw.test/v1/telemetry";
const HEADERS = { "content-type": "application/json" };

it("answers and forwards every request like the original", async () => {
  for (const { name, url, init, env } of requests()) {
    const settings = { ...ENV, ...env } as Env;
    const expected = await outcome(original, init, settings, url ?? URL);
    expect(await outcome(ported, init, settings, url ?? URL), name).toEqual(expected);
  }
});

it("judges random documents like the original", { timeout: 600_000 }, async () => {
  const seed = Number(process.env.SEED ?? 1);
  const count = Number(process.env.COUNT ?? 1500);
  const statuses = new Map<number, number>();
  for (let index = 0; index < count; index++) {
    const body = document(seed * 1_000_000 + index);
    const init = { method: "POST", headers: HEADERS, body };
    const expected = await outcome(original, init, ENV, URL);
    expect(await outcome(ported, init, ENV, URL), body.slice(0, 2000)).toEqual(expected);
    statuses.set(expected.status, (statuses.get(expected.status) ?? 0) + 1);
  }
  // The comparison means something only when all outcomes occur often.
  for (const status of [202, 400, 422]) {
    expect(statuses.get(status) ?? 0, `replies with ${status}`).toBeGreaterThan(count / 40);
  }
});
