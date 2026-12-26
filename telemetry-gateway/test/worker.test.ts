import { afterEach, describe, expect, it, vi } from "vitest";
import worker, { type Env } from "../src/index";

const ENV: Env = { POSTHOG_KEY: "phc_test", POSTHOG_HOST: "https://ph.test" };

const VALID_BATCH = {
  schema_version: "1.0",
  tier: "A",
  install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
  client: { decepticon_version: "1.1.13", os: "linux" },
  events: [{ type: "tool.call", ts: 1718880000, tool: "nmap", status: "ok" }],
};

function post(body: unknown, headers: Record<string, string> = {}): Request {
  return new Request("https://gw.test/v1/telemetry", {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

// Use an actual Request body stream, with no prefetch, so an overflow test can
// observe cancellation and prove that the tail was never requested.
function streamPost(
  chunks: Uint8Array[],
  headers: Record<string, string> = {},
  readError?: Error,
) {
  let index = 0;
  const cancel = vi.fn();
  const pull = vi.fn((controller: ReadableStreamDefaultController<Uint8Array>) => {
    if (index < chunks.length) {
      controller.enqueue(chunks[index++]);
    } else if (readError) {
      controller.error(readError);
    } else {
      controller.close();
    }
  });
  const stream = new ReadableStream<Uint8Array>({ pull, cancel }, { highWaterMark: 0 });
  const init: RequestInit & { duplex: "half" } = {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: stream,
    duplex: "half",
  };
  return {
    request: new Request("https://gw.test/v1/telemetry", init),
    cancel,
    pull,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

/** `.json()` is typed `unknown` under workers-types — cast for assertions. */
const body = async (r: Response): Promise<Record<string, unknown>> =>
  (await r.json()) as Record<string, unknown>;

const okFetch = () => vi.fn(async (_url: string, _init: RequestInit) => new Response("ok", { status: 200 }));

describe("telemetry gateway worker", () => {
  it("accepts a valid batch and forwards to PostHog (202)", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);

    const res = await worker.fetch(post(VALID_BATCH), ENV);
    expect(res.status).toBe(202);
    expect(await body(res)).toEqual({ accepted: 1 });

    // Forwarded exactly once, to the configured host, with the secret key.
    expect(fetchMock).toHaveBeenCalledOnce();
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("https://ph.test/batch/");
    const sent = JSON.parse(init.body as string);
    expect(sent.api_key).toBe("phc_test");
    expect(sent.batch[0].event).toBe("tool.call");
    expect(sent.batch[0].distinct_id).toBe(VALID_BATCH.install_id);
    expect(sent.batch[0].properties.schema_version).toBe(VALID_BATCH.schema_version);
    expect(sent.batch[0].properties.source).toBe("telemetry");
    // Privacy: no IP anywhere in the forwarded payload.
    expect(JSON.stringify(sent)).not.toMatch(/cf-connecting|\bip\b/i);
  });

  it("rejects raw target IP with 422 and never forwards or echoes it", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);

    const leaky = {
      ...VALID_BATCH,
      events: [{ type: "tool.call", ts: 1, tool: "10.0.0.5" }],
    };
    const res = await worker.fetch(post(leaky), ENV);
    expect(res.status).toBe(422);
    const b = await body(res);
    expect(b.error).toBe("tier_c_content_rejected");
    expect(b.klass).toBe("ipv4");
    expect(JSON.stringify(b)).not.toContain("10.0.0.5"); // value never echoed
    expect(fetchMock).not.toHaveBeenCalled(); // never forwarded
  });

  it("rejects a trajectory step whose reasoning still leaks a raw IP (422)", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);
    const leaky = {
      ...VALID_BATCH,
      tier: "R",
      events: [{ type: "trajectory.step", ts: 1, role: "agent", text: "exploit 10.0.0.5 via SQLi" }],
    };
    const res = await worker.fetch(post(leaky), ENV);
    expect(res.status).toBe(422);
    const b = await body(res);
    expect(b.klass).toBe("ipv4");
    expect(JSON.stringify(b)).not.toContain("10.0.0.5");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("preserves a drop tally path as drop_source without letting the client spoof source", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);
    const dropBatch = {
      ...VALID_BATCH,
      events: [
        {
          type: "telemetry.drop",
          ts: 1718880000,
          category: "url",
          count: 2,
          source: "event",
          event_type: "tool.call",
        },
      ],
    };
    const res = await worker.fetch(post(dropBatch), ENV);
    expect(res.status).toBe(202);
    const sent = JSON.parse(fetchMock.mock.calls[0][1].body as string);
    expect(sent.batch[0].event).toBe("telemetry.drop");
    expect(sent.batch[0].properties.source).toBe("telemetry");
    expect(sent.batch[0].properties.drop_source).toBe("event");
    expect(sent.batch[0].properties.event_type).toBe("tool.call");
    expect(sent.batch[0].properties.category).toBe("url");
  });

  it("forwards a properly masked trajectory step (202)", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);
    const masked = {
      ...VALID_BATCH,
      tier: "R",
      events: [{ type: "trajectory.step", ts: 1, role: "agent", text: "exploit <HOST_1> via SQLi" }],
    };
    const res = await worker.fetch(post(masked), ENV);
    expect(res.status).toBe(202);
  });

  it("rejects an off-contract field with 400 (schema)", async () => {
    const fetchMock = okFetch();
    vi.stubGlobal("fetch", fetchMock);
    const res = await worker.fetch(post({ ...VALID_BATCH, raw_prompt: "secret" }), ENV);
    expect(res.status).toBe(400);
    expect((await body(res)).error).toBe("schema_validation_failed");
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("rejects non-JSON content-type with 415", async () => {
    const res = await worker.fetch(post(VALID_BATCH, { "content-type": "text/plain" }), ENV);
    expect(res.status).toBe(415);
  });

  it("rejects invalid JSON with 400", async () => {
    const res = await worker.fetch(post("{not json", {}), ENV);
    expect(res.status).toBe(400);
    expect((await body(res)).error).toBe("invalid_json");
  });

  describe("streaming body budget", () => {
    const encoder = new TextEncoder();
    const defaultLimit = 256 * 1024;

    function boundaryEnv(maxBody?: string) {
      const fetchMock = okFetch();
      const limit = vi.fn(async () => ({ success: true }));
      vi.stubGlobal("fetch", fetchMock);
      const env: Env = {
        ...ENV,
        RATE_LIMITER: { limit },
        ...(maxBody === undefined ? {} : { MAX_BODY_BYTES: maxBody }),
      };
      return { env, fetchMock, limit };
    }

    it.each([undefined, "1"])(
      "cancels overflow with Content-Length %s without pulling the tail or forwarding",
      async (declared) => {
        const { env, fetchMock, limit } = boundaryEnv();
        const fixture = streamPost(
          [encoder.encode(" ".repeat(defaultLimit)), encoder.encode(" "), encoder.encode("tail")],
          declared === undefined ? {} : { "content-length": declared },
        );
        const res = await worker.fetch(fixture.request, env);
        expect(res.status).toBe(413);
        expect(await body(res)).toEqual({ error: "payload_too_large" });
        expect(fixture.pull).toHaveBeenCalledTimes(2);
        expect(fixture.cancel).toHaveBeenCalledOnce();
        expect(fetchMock).not.toHaveBeenCalled();
        expect(limit).not.toHaveBeenCalled();
      },
    );

    it.each([undefined, "1"])(
      "accepts exactly the default byte budget with Content-Length %s",
      async (declared) => {
        const { env, fetchMock, limit } = boundaryEnv();
        const payload = JSON.stringify(VALID_BATCH);
        const bytes = encoder.encode(payload);
        const fixture = streamPost(
          [bytes, encoder.encode(" ".repeat(defaultLimit - bytes.byteLength))],
          declared === undefined ? {} : { "content-length": declared },
        );
        const res = await worker.fetch(fixture.request, env);
        expect(res.status).toBe(202);
        expect(await body(res)).toEqual({ accepted: 1 });
        expect(fetchMock).toHaveBeenCalledOnce();
        expect(limit).toHaveBeenCalledOnce();
        expect(fixture.cancel).not.toHaveBeenCalled();
      },
    );

    it("preserves a multibyte code point split across chunks at an exact configured limit", async () => {
      const text = "Check <HOST_1> with a synthetic \u{1f680} marker";
      const payload = JSON.stringify({
        ...VALID_BATCH,
        tier: "R",
        events: [{ type: "trajectory.step", ts: 1, role: "agent", text }],
      });
      const bytes = encoder.encode(payload);
      const split = encoder.encode(payload.slice(0, payload.indexOf("\u{1f680}"))).byteLength + 1;
      const { env, fetchMock, limit } = boundaryEnv(String(bytes.byteLength));
      const fixture = streamPost([
        bytes.subarray(0, split),
        bytes.subarray(split, split + 1),
        bytes.subarray(split + 1),
      ]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(202);
      expect(limit).toHaveBeenCalledOnce();
      expect(fetchMock).toHaveBeenCalledOnce();
      const sent = JSON.parse(fetchMock.mock.calls[0][1].body as string);
      expect(sent.batch[0].properties.text).toBe(text);
    });

    it("counts Unicode bytes rather than UTF-16 characters and cancels before the tail", async () => {
      const payload = JSON.stringify({
        ...VALID_BATCH,
        tier: "R",
        events: [{ type: "trajectory.step", ts: 1, role: "agent", text: "\u{1f680}".repeat(20) }],
      });
      const bytes = encoder.encode(payload);
      expect(bytes.byteLength).toBeGreaterThan(payload.length);
      const { env, fetchMock, limit } = boundaryEnv(String(payload.length));
      const fixture = streamPost([bytes, encoder.encode("unread tail")]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(413);
      expect(fixture.pull).toHaveBeenCalledOnce();
      expect(fixture.cancel).toHaveBeenCalledOnce();
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("enforces the default budget for a Unicode body whose character count fits", async () => {
      const payload = JSON.stringify({ text: "\u{1f680}".repeat(defaultLimit / 4) });
      expect(payload.length).toBeLessThan(defaultLimit);
      expect(encoder.encode(payload).byteLength).toBeGreaterThan(defaultLimit);
      const { env, fetchMock, limit } = boundaryEnv();
      const fixture = streamPost([encoder.encode(payload), encoder.encode("unread tail")]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(413);
      expect(fixture.pull).toHaveBeenCalledOnce();
      expect(fixture.cancel).toHaveBeenCalledOnce();
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("accepts a valid configured budget above the default", async () => {
      const configured = defaultLimit + 17;
      const bytes = encoder.encode(JSON.stringify(VALID_BATCH));
      const { env, fetchMock, limit } = boundaryEnv(String(configured));
      const fixture = streamPost([bytes, encoder.encode(" ".repeat(configured - bytes.byteLength))]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(202);
      expect(fetchMock).toHaveBeenCalledOnce();
      expect(limit).toHaveBeenCalledOnce();
    });

    it("rejects a configured budget exceeded by exactly one byte", async () => {
      const bytes = encoder.encode(JSON.stringify(VALID_BATCH));
      const { env, fetchMock, limit } = boundaryEnv(String(bytes.byteLength - 1));
      const fixture = streamPost([bytes.subarray(0, bytes.byteLength - 1), bytes.subarray(-1)]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(413);
      expect(fixture.cancel).toHaveBeenCalledOnce();
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("rejects an oversized declared length without reading any body", async () => {
      const { env, fetchMock, limit } = boundaryEnv("64");
      const fixture = streamPost([encoder.encode("unread")], { "content-length": "65" });
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(413);
      expect(fixture.pull).not.toHaveBeenCalled();
      expect(fixture.cancel).toHaveBeenCalledOnce();
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it.each(["", "NaN", "Infinity", "0", "-1", "1.5", "1e3", " 64 ", "9007199254740992"])(
      "fails closed on invalid configured budget %j without consuming a body",
      async (configured) => {
        const { env, fetchMock, limit } = boundaryEnv(configured);
        const fixture = streamPost([encoder.encode(JSON.stringify(VALID_BATCH))]);
        const res = await worker.fetch(fixture.request, env);
        expect(res.status).toBe(500);
        expect(await body(res)).toEqual({ error: "invalid_body_limit" });
        expect(fixture.pull).not.toHaveBeenCalled();
        expect(fixture.cancel).toHaveBeenCalledOnce();
        expect(fetchMock).not.toHaveBeenCalled();
        expect(limit).not.toHaveBeenCalled();
      },
    );

    it.each(["", "NaN", "Infinity", "-1", "1.5", "1e3", "1, 2", "9007199254740992"])(
      "fails closed on invalid Content-Length %j without consuming a body",
      async (declared) => {
        const { env, fetchMock, limit } = boundaryEnv();
        const fixture = streamPost([encoder.encode(JSON.stringify(VALID_BATCH))], {
          "content-length": declared,
        });
        const res = await worker.fetch(fixture.request, env);
        expect(res.status).toBe(400);
        expect(await body(res)).toEqual({ error: "invalid_content_length" });
        expect(fixture.pull).not.toHaveBeenCalled();
        expect(fixture.cancel).toHaveBeenCalledOnce();
        expect(fetchMock).not.toHaveBeenCalled();
        expect(limit).not.toHaveBeenCalled();
      },
    );

    it("maps stream read failures to a value-free 400 without forwarding or limiting", async () => {
      const { env, fetchMock, limit } = boundaryEnv();
      const fixture = streamPost(
        [encoder.encode('{"partial":')],
        {},
        new Error("synthetic-private-body-do-not-echo"),
      );
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(400);
      expect(await body(res)).toEqual({ error: "unreadable_body" });
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it.each([new Uint8Array([0xff]), new Uint8Array([0xf0, 0x9f])])(
      "rejects malformed or incomplete UTF-8 without forwarding",
      async (bytes) => {
        const { env, fetchMock, limit } = boundaryEnv();
        const fixture = streamPost([bytes]);
        const res = await worker.fetch(fixture.request, env);
        expect(res.status).toBe(400);
        expect(await body(res)).toEqual({ error: "unreadable_body" });
        expect(fetchMock).not.toHaveBeenCalled();
        expect(limit).not.toHaveBeenCalled();
      },
    );

    it("rejects streamed malformed JSON before limiting or forwarding", async () => {
      const { env, fetchMock, limit } = boundaryEnv();
      const fixture = streamPost([encoder.encode('{"partial":'), encoder.encode("}")]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(400);
      expect(await body(res)).toEqual({ error: "invalid_json" });
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("preserves schema rejection on the streaming path", async () => {
      const { env, fetchMock, limit } = boundaryEnv();
      const fixture = streamPost([encoder.encode(JSON.stringify({ ...VALID_BATCH, extra: true }))]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(400);
      expect((await body(res)).error).toBe("schema_validation_failed");
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("preserves Tier-C rejection on the streaming path", async () => {
      const { env, fetchMock, limit } = boundaryEnv();
      const fixture = streamPost([encoder.encode(JSON.stringify({
        ...VALID_BATCH,
        events: [{ type: "tool.call", ts: 1, tool: "10.0.0.5" }],
      }))]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(422);
      expect((await body(res)).error).toBe("tier_c_content_rejected");
      expect(fetchMock).not.toHaveBeenCalled();
      expect(limit).not.toHaveBeenCalled();
    });

    it("preserves a denied rate limit on the streaming path", async () => {
      const { env, fetchMock, limit } = boundaryEnv();
      limit.mockResolvedValue({ success: false });
      const fixture = streamPost([encoder.encode(JSON.stringify(VALID_BATCH))]);
      const res = await worker.fetch(fixture.request, env);
      expect(res.status).toBe(429);
      expect(await body(res)).toEqual({ error: "rate_limited" });
      expect(limit).toHaveBeenCalledOnce();
      expect(fetchMock).not.toHaveBeenCalled();
    });
  });

  it("rejects a GET on the ingest path with 405", async () => {
    const res = await worker.fetch(new Request("https://gw.test/v1/telemetry"), ENV);
    expect(res.status).toBe(405);
  });

  it("serves a health check on GET /", async () => {
    const res = await worker.fetch(new Request("https://gw.test/"), ENV);
    expect(res.status).toBe(200);
    expect((await body(res)).ok).toBe(true);
  });

  it("returns 502 when PostHog is unavailable", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("nope", { status: 500 })));
    const res = await worker.fetch(post(VALID_BATCH), ENV);
    expect(res.status).toBe(502);
  });

  it("enforces the rate limiter when bound (429)", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("ok", { status: 200 })));
    const env: Env = { ...ENV, RATE_LIMITER: { limit: async () => ({ success: false }) } };
    const res = await worker.fetch(post(VALID_BATCH), env);
    expect(res.status).toBe(429);
  });
});
