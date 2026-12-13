import { createServer } from "node:http";
import { describe, expect, it } from "vitest";
import { assistantGraphRegistered } from "./assistantGraph.js";

async function withServer(
  status: number,
  payload: unknown,
  run: (apiUrl: string, seen: { path: string; body: string }) => Promise<void>,
) {
  const seen = { path: "", body: "" };
  const server = createServer((request, response) => {
    seen.path = request.url || "";
    request.on("data", (chunk) => { seen.body += chunk; });
    request.on("end", () => {
      response.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify(payload));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("No HTTP listener");
  try {
    await run(`http://127.0.0.1:${address.port}`, seen);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
}

describe("assistantGraphRegistered", () => {
  it("returns true when the server lists the requested graph", async () => {
    await withServer(200, [{ graph_id: "decepticon" }, { graph_id: "autobot" }], async (apiUrl, seen) => {
      await expect(assistantGraphRegistered("autobot", apiUrl)).resolves.toBe(true);
      expect(seen.path).toBe("/assistants/search");
      expect(JSON.parse(seen.body).graph_id).toBe("autobot");
    });
  });

  it("returns false when the server has no such graph", async () => {
    await withServer(200, [{ graph_id: "decepticon" }, { graph_id: "soundwave" }], async (apiUrl) => {
      await expect(assistantGraphRegistered("autobot", apiUrl)).resolves.toBe(false);
    });
  });

  it("returns false for an empty registry", async () => {
    await withServer(200, [], async (apiUrl) => {
      await expect(assistantGraphRegistered("autobot", apiUrl)).resolves.toBe(false);
    });
  });

  it("returns false when the search request fails", async () => {
    await withServer(404, { detail: "Not Found" }, async (apiUrl) => {
      await expect(assistantGraphRegistered("autobot", apiUrl)).resolves.toBe(false);
    });
  });

  it("returns false for a malformed response body", async () => {
    await withServer(200, { graph_id: "autobot" }, async (apiUrl) => {
      await expect(assistantGraphRegistered("autobot", apiUrl)).resolves.toBe(false);
    });
  });
});
