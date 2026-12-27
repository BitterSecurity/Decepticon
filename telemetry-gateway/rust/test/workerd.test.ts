// Runs both gateways in the Workers runtime itself, with a rate limiter and a
// PostHog that exists only here.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import { convertV4MiniflareOptions, Miniflare, Response } from "miniflare";
import { expect, it } from "vitest";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

const EVENT = { type: "tool.call", ts: 1718880000.5, tool: "nmap" };
const BATCH = {
  schema_version: "1.0",
  tier: "A",
  install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
  client: { decepticon_version: "1.1.13", os: "linux" },
  events: [EVENT],
};

async function original() {
  const built = await build({ entryPoints: [here("../../src/index.ts")], bundle: true, format: "esm", write: false });
  return [{ type: "ESModule", path: "index.js", contents: built.outputFiles[0].text }];
}

function ported() {
  const files = { "worker.mjs": "ESModule", "dist/gateway.js": "ESModule", "dist/gateway_bg.wasm": "CompiledWasm" };
  return Object.entries(files).map(([path, type]) => ({ type, path, contents: readFileSync(here(`../${path}`)) }));
}

function longStream() {
  return new ReadableStream({
    start(controller) {
      for (let count = 0; count < 9; count++) controller.enqueue(new Uint8Array(32768).fill(32));
      controller.close();
    },
  });
}

async function outcomes(modules: object[]) {
  const sent: unknown[] = [];
  let status = 200;
  const runtime = new Miniflare(
    convertV4MiniflareOptions({
      modules,
      compatibilityDate: "2025-06-01",
      bindings: { POSTHOG_KEY: "phc_test", POSTHOG_HOST: "https://ph.test", MAX_BODY_BYTES: "262144" },
      ratelimits: { RATE_LIMITER: { namespace_id: "1001", simple: { limit: 4, period: 60 } } },
      outboundService: async (request: Request) => {
        sent.push([request.url, request.method, request.headers.get("content-type"), await request.text()]);
        return new Response("ok", { status });
      },
    } as never),
  );
  const replies: unknown[] = [];
  const send = async (init: object, path = "/v1/telemetry") => {
    const reply = await runtime.dispatchFetch(`http://gw.test${path}`, init);
    replies.push([reply.status, reply.headers.get("content-type"), await reply.text()]);
  };
  const post = (body: unknown) =>
    send({ method: "POST", headers: { "content-type": "application/json" }, body, duplex: "half" });
  try {
    await send({}, "/");
    await post("{");
    await post("{}");
    await post(" ".repeat(262145));
    await post(longStream());
    await post(JSON.stringify({ ...BATCH, events: [{ ...EVENT, tool: "10.0.0.5" }] }));
    await post(JSON.stringify({ ...BATCH, events: Array(500).fill(EVENT) }));
    status = 500;
    await post(JSON.stringify(BATCH));
    status = 200;
    for (let count = 0; count < 4; count++) await post(JSON.stringify(BATCH));
  } finally {
    await runtime.dispose();
  }
  return { replies, sent };
}

// The limiter counts in whole minutes, so a run that crosses one is repeated.
it("behaves like the original in the Workers runtime", { timeout: 60_000, retry: 2 }, async () => {
  const expected = await outcomes(await original());
  const statuses = expected.replies.map((reply) => (reply as [number])[0]);
  expect(statuses).toEqual([200, 400, 400, 413, 413, 422, 202, 502, 202, 202, 429, 429]);
  expect(expected.sent).toHaveLength(4);
  expect(await outcomes(ported())).toEqual(expected);
});
