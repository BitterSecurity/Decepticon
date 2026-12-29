import { createServer } from "node:http";
import { Client } from "@langchain/langgraph-sdk";
import { afterEach, describe, expect, it, vi } from "vitest";
import { apiAuthHeaders, apiKeyForApiUrl, quantumClientConfig } from "./apiAuth.js";
import { assistantGraphRegistered } from "../commands/assistantGraph.js";

afterEach(() => vi.unstubAllEnvs());

describe("Quantum API credential boundary", () => {
  it("uses the installation token only for local Quantum origins", () => {
    vi.stubEnv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-install-token");
    vi.stubEnv("LANGGRAPH_API_KEY", "synthetic-compose-alias");
    vi.stubEnv("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "synthetic-remote-token");
    expect(apiAuthHeaders("http://127.0.0.1:2024")).toEqual({ "x-api-key": "synthetic-install-token" });
    expect(apiAuthHeaders("http://langgraph:2024")).toEqual({ "x-api-key": "synthetic-install-token" });
    expect(apiAuthHeaders("https://remote.example")).toEqual({ "x-api-key": "synthetic-remote-token" });
    expect(apiAuthHeaders("http://localhost.evil.example")).toEqual({ "x-api-key": "synthetic-remote-token" });
    vi.stubEnv("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "");
    expect(apiKeyForApiUrl("https://remote.example")).toBeNull();
    expect(apiAuthHeaders("https://remote.example")).toEqual({});
  });

  it("suppresses the SDK's automatic environment key on remote URLs", async () => {
    vi.stubEnv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-install-token");
    vi.stubEnv("LANGGRAPH_API_KEY", "synthetic-compose-alias");
    vi.stubEnv("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "");
    let forwarded = "unobserved";
    const client = new Client({
      ...quantumClientConfig("https://remote.example"),
      callerOptions: {
        maxRetries: 0,
        fetch: async (_url, init) => {
          forwarded = new Headers(init?.headers).get("x-api-key") ?? "";
          return new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } });
        },
      },
    });
    await expect(client.assistants.search({ limit: 1 })).resolves.toEqual([]);
    expect(forwarded).toBe("");
  });

  it("does not follow an authenticated API redirect to another origin", async () => {
    vi.stubEnv("DECEPTICON_QUANTUM_API_TOKEN", "synthetic-install-token");
    let redirected = 0;
    const sink = createServer((_req, response) => { redirected++; response.end("ok"); });
    await new Promise<void>((resolve) => sink.listen(0, "127.0.0.1", resolve));
    const sinkAddress = sink.address();
    if (!sinkAddress || typeof sinkAddress === "string") throw new Error("sink listener missing");
    const source = createServer((_req, response) => {
      response.writeHead(302, { Location: `http://127.0.0.1:${sinkAddress.port}/` }).end();
    });
    await new Promise<void>((resolve) => source.listen(0, "127.0.0.1", resolve));
    const sourceAddress = source.address();
    if (!sourceAddress || typeof sourceAddress === "string") throw new Error("source listener missing");
    try {
      await expect(assistantGraphRegistered("decepticon", `http://127.0.0.1:${sourceAddress.port}`)).resolves.toBe(false);
      const client = new Client({
        ...quantumClientConfig(`http://127.0.0.1:${sourceAddress.port}`),
        callerOptions: { maxRetries: 0 },
      });
      await expect(client.assistants.search({ limit: 1 })).rejects.toThrow();
      expect(redirected).toBe(0);
    } finally {
      source.closeAllConnections();
      sink.closeAllConnections();
      await Promise.all([
        new Promise<void>((resolve) => source.close(() => resolve())),
        new Promise<void>((resolve) => sink.close(() => resolve())),
      ]);
    }
  });
});
