import { createServer } from "node:http";
import { once } from "node:events";
import { createRequire } from "node:module";
import { Client } from "@langchain/langgraph-sdk";
import { expect, it } from "vitest";
import { requestConfirmedPause, UnconfirmedPauseError, type PauseCancelClient } from "./pauseCancel.js";

it("rejects HTTP 202 wait-cancel after the SDK treats it as success", async () => {
  const sdkPath = createRequire(import.meta.url).resolve("@langchain/langgraph-sdk");
  expect(sdkPath).toContain("@langchain/langgraph-sdk");
  const server = createServer((_request, response) => {
    response.writeHead(202).end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected loopback listener");
  const client = new Client({ apiUrl: `http://127.0.0.1:${address.port}` });
  try {
    await expect(client.runs.cancel("thread-202", "run-202", true, "interrupt")).resolves.toBeUndefined();
    await expect(
      requestConfirmedPause(client as unknown as PauseCancelClient, "thread-202", "run-202", new AbortController().signal),
    ).rejects.toBeInstanceOf(UnconfirmedPauseError);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
