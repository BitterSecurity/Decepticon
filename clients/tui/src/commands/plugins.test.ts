import { createServer } from "node:http";
import { once } from "node:events";
import { expect, it, vi } from "vitest";

import plugins from "./plugins.js";
import type { CommandContext } from "./types.js";

async function withBundleApi(
  toggleSupported: boolean | undefined,
  check: (requests: string[]) => Promise<void>,
): Promise<void> {
  const requests: string[] = [];
  const server = createServer((request, response) => {
    requests.push(`${request.method} ${request.url}`);
    response.setHeader("Content-Type", "application/json");
    if (request.method === "GET" && request.url === "/_decepticon/bundles") {
      response.end(JSON.stringify({
        bundles: [
          { name: "standard", enabled: true, graphs: ["decepticon"] },
          { name: "plugins", enabled: false, graphs: ["vulnresearch"] },
        ],
        ...(toggleSupported === undefined ? {} : { toggle_supported: toggleSupported }),
      }));
      return;
    }
    if (request.method === "POST" && request.url?.startsWith("/_decepticon/bundles/")) {
      response.end(JSON.stringify({ bundle: "plugins", enabled: true, graphs: ["vulnresearch"], skipped: [] }));
      return;
    }
    response.writeHead(404).end('{}');
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Missing server port");
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  try {
    await check(requests);
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
}

function invoke(args: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error(`No /plugins response for ${args}`)), 2_000);
    const context: CommandContext = {
      addSystemEvent(value) { clearTimeout(timeout); resolve(value); },
      clearEvents() {},
      submit() {},
      resume() {},
      exit() {},
    };
    plugins.execute(args, context);
  });
}

it("shows the Rust bundle inventory without offering unavailable toggles", async () => {
  await withBundleApi(false, async requests => {
    const listing = await invoke("");
    expect(listing).toContain("[on]  standard");
    expect(listing).toContain("[off] plugins");
    expect(listing).toContain("Bundle changes are unavailable");
    expect(listing).not.toContain("/plugins enable <name>");
    expect(await invoke("enable plugins")).toContain("Bundle changes are unavailable");
    expect(await invoke("disable plugins")).toContain("Bundle changes are unavailable");
    expect(requests).toEqual(Array(3).fill("GET /_decepticon/bundles"));
  });
});

it("keeps legacy Python bundle toggles when the capability field is absent", async () => {
  await withBundleApi(undefined, async requests => {
    const listing = await invoke("");
    expect(listing).toContain("/plugins enable <name>");
    expect(await invoke("enable plugins")).toContain("Bundle 'plugins' enabled.");
    expect(requests).toEqual([
      "GET /_decepticon/bundles",
      "GET /_decepticon/bundles",
      "POST /_decepticon/bundles/plugins/enable",
    ]);
  });
});
