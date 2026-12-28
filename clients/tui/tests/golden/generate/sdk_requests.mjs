// Records the requests @langchain/langgraph-sdk sends for every operation the
// terminal client uses, against a loopback server.
// Usage: node sdk_requests.mjs > ../sdk_requests.json (NODE_PATH-free: run from
// a directory where the SDK is installed, passing this file's path).
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const require = createRequire(`${process.cwd()}/package.json`);
const { Client } = await import(pathToFileURL(require.resolve("@langchain/langgraph-sdk")));

const requests = [];
const skipped = new Set(["host", "connection", "content-length", "accept-encoding"]);
const server = createServer((request, response) => {
  const chunks = [];
  request.on("data", chunk => chunks.push(chunk));
  request.on("end", () => {
    const headers = Object.fromEntries(Object.entries(request.headers).filter(([name]) => !skipped.has(name)).sort());
    requests.push({ method: request.method, url: request.url, headers, body: Buffer.concat(chunks).toString() });
    if (!request.url.includes("/stream")) return void response.writeHead(200, { "content-type": "application/json" }).end("{}");
    if (request.method === "GET") return void response.writeHead(200, { "content-type": "text/event-stream" }).end('id: 2\nevent: values\ndata: {"b":2}\n\n');
    response.writeHead(200, { "content-type": "text/event-stream", location: "/threads/t/runs/r/stream" });
    response.write('id: 1\nevent: metadata\ndata: {"run_id":"r"}\n\n');
    setTimeout(() => response.destroy(), 50);
  });
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
// As `quantumClientConfig` of the terminal client in `clients/cli` does.
const client = new Client({
  apiUrl: `http://127.0.0.1:${server.address().port}/`,
  apiKey: "secret-key",
  onRequest: (_url, init) => ({ ...init, redirect: "manual" }),
});
const metadata = { assistantId: "decepticon", title: "né" };
await client.threads.create({ metadata });
await client.threads.update("t", { metadata });
await client.threads.get("t");
await client.threads.search({ metadata, sortBy: "updated_at", sortOrder: "desc", limit: 100, offset: 5 });
await client.threads.getState("t");
await client.runs.cancel("t", "r", true, "rollback");
await client.runs.cancel("t", "r", false, "interrupt");
const events = [];
const options = { streamMode: ["values", "messages", "updates", "custom"], streamSubgraphs: true, streamResumable: true, onDisconnect: "continue" };
for await (const event of client.runs.stream("t", "decepticon", { input: { messages: [] }, config: { configurable: { a: 1 } }, ...options })) events.push(event);
for await (const event of client.runs.joinStream("t", "r", { lastEventId: "9", cancelOnDisconnect: false })) events.push(event);
process.stdout.write(`${JSON.stringify({ requests, events }, null, 2)}\n`);
server.closeAllConnections();
server.close();
