import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { expect, it, vi } from "vitest";
import { listThreads } from "./threadStore.js";

const source = new URL("../../../../contracts/history/pages.json", import.meta.url);
const cases: { name: string; count: number; legacy: boolean; offsets: number[] }[] =
  JSON.parse(readFileSync(source, "utf8"));

it.each(cases)("saved conversation pages: $name", async ({ count, legacy, offsets }) => {
  const rows = Array.from({ length: count }, (_, index) => ({
    thread_id: String(index),
    updated_at: new Date(Date.UTC(2026, 0, 1) - index * 1000).toISOString(),
    metadata: { title: "Same title", engagement_name: index === count - 1 ? "saved" : "other" },
  }));
  const requests: number[] = [];
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const { limit, offset } = JSON.parse(body);
    if (request.url !== "/threads/search" || limit !== 100 || offset !== offsets[requests.length]) {
      response.writeHead(400).end("Unexpected page");
      return;
    }
    requests.push(offset);
    const end = Math.min(count, offset + limit);
    response.setHeader("Content-Type", "application/json");
    if (!legacy) {
      response.setHeader("X-Pagination-Total", Math.min(count, end + 1));
      if (end < count) response.setHeader("X-Pagination-Next", end);
    }
    response.end(JSON.stringify(rows.slice(offset, end)));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("Expected a TCP port");
    vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
    const threads = await listThreads({ scope: "all" });
    expect(requests).toEqual(offsets);
    expect(threads.map((thread) => thread.threadId)).toEqual(rows.map((row) => row.thread_id));
    expect(threads.map(thread => thread.title)).toEqual(rows.map(row => row.metadata.title));
    expect(threads.at(-1)?.engagementName).toBe(count ? "saved" : undefined);
  } finally {
    vi.unstubAllEnvs();
    server.close();
  }
});
