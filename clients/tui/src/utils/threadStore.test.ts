import { once } from "node:events";
import { createServer } from "node:http";
import { expect, it, vi } from "vitest";
// Load the SDK before starting the first timed fixture. A late import can
// otherwise outlive the test and send its request to the next fixture.
import { listThreads } from "./threadStore.js";

it("reports session-list authentication failure instead of an empty history", async () => {
  const server = createServer((_request, response) => {
    response.writeHead(401, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ detail: "Session access denied" }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") {
    throw new TypeError("Expected the fixture to listen on a TCP port");
  }
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);

  try {
    await expect(listThreads()).rejects.toThrow("Session access denied");
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("retrieves scoped history beyond twenty and refuses foreign or legacy resumes", async () => {
  // Given a real HTTP fixture serving paginated SDK thread requests.
  const requests: Record<string, unknown>[] = [];
  let extra: Record<string, unknown>[] | undefined;
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    response.setHeader("Content-Type", "application/json");
    if (request.url === "/threads/search") {
      const query = JSON.parse(body);
      requests.push(query);
      const row = (i: number) => ({
        thread_id: `t-${i}`, updated_at: "2026-10-17",
        metadata: { engagement_name: "A", assistantId: "soundwave" },
      });
      const rows = Array.from({ length: 100 }, (_, i) => row(i));
      const tail = extra ?? Array.from({ length: 5 }, (_, i) => row(i + 100));
      response.end(JSON.stringify([...rows, ...tail].slice(query.offset, query.offset + query.limit)));
    } else response.end(JSON.stringify({ thread_id: request.url?.split("/").pop(), updated_at: "2026-10-17", metadata: request.url === "/threads/legacy" ? {} : { engagement_name: "B", assistantId: "soundwave" } }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  try {
    const { listThreads, validateThread } = await import("./threadStore.js");
    // When the default listing traverses every page.
    const entries = await listThreads();
    // Then older entries remain accessible and scope is supplied on each request.
    expect(entries).toHaveLength(105);
    expect(requests.map(request => request.offset)).toEqual([0, 99]);
    expect(requests.every(request => JSON.stringify(request.metadata) === JSON.stringify({ engagement_name: "A" }))).toBe(true);
    await expect(listThreads({ assistantId: "decepticon" })).rejects.toThrow("Session list scope mismatch");
    expect(await listThreads({ assistantId: "soundwave" })).toHaveLength(105);
    const metadata = { engagement_name: "A", title: "기록 🔒" };
    extra = [{ thread_id: "one", metadata }, { thread_id: "two", metadata }];
    expect((await listThreads()).slice(-2).map(row => row.threadId)).toEqual(["one", "two"]);
    extra = [{ thread_id: "t-0", metadata }];
    await expect(listThreads()).rejects.toThrow("Invalid or repeated session ID");
    extra = [{ thread_id: " ", metadata }];
    await expect(listThreads()).rejects.toThrow("Invalid or repeated session ID");
    extra = [{ thread_id: "other", metadata: { ...metadata, engagement_name: "B" } }];
    await expect(listThreads()).rejects.toThrow("Session list scope mismatch");
    expect((await listThreads({ scope: "all" })).at(-1)?.engagementName).toBe("B");
    extra = [{ thread_id: "other", metadata: { ...metadata, workspace_path: "/unrelated" } }];
    await expect(listThreads()).rejects.toThrow("Session list scope mismatch");
    extra = [{ thread_id: "old", metadata: {} }];
    await expect(listThreads()).rejects.toThrow("Session list scope mismatch");
    expect((await listThreads({ scope: "legacy" })).map(row => row.threadId)).toEqual(["old"]);
    await expect(validateThread("foreign")).rejects.toThrow("different engagement");
    await expect(validateThread("legacy")).rejects.toThrow("Legacy session");
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("adopts a legacy session only after explicit confirmation and refuses foreign checkpoint state", async () => {
  // Given old metadata with a supported assistant and a matching checkpoint.
  let metadata: Record<string, unknown> = { decepticon_assistant: "soundwave", title: "old history" };
  let checkpointEngagement = "A";
  let updates = 0;
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    response.setHeader("Content-Type", "application/json");
    if (request.url?.endsWith("/state")) { response.end(JSON.stringify({ values: { engagement_name: checkpointEngagement, workspace_path: "/workspace" } })); return; }
    if (request.method === "PATCH") { updates++; metadata = { ...metadata, ...JSON.parse(body).metadata }; }
    response.end(JSON.stringify({ thread_id: "legacy", updated_at: "2026-10-17", metadata }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", "/workspace");
  try {
    const { claimLegacyThread } = await import("./threadStore.js");
    // When the operator explicitly adopts that session.
    const adopted = await claimLegacyThread("legacy");
    // Then scope and assistant persist, while a conflicting checkpoint cannot be adopted.
    expect(adopted.engagementName).toBe("A");
    expect(adopted.assistantId).toBe("soundwave");
    expect(updates).toBe(1);
    metadata = { assistantId: "soundwave" };
    checkpointEngagement = "B";
    await expect(claimLegacyThread("legacy")).rejects.toThrow("different engagement");
    expect(updates).toBe(1);
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("resumes only sessions bound to the current engagement and runtime workspace", async () => {
  const writes: Record<string, unknown>[] = [];
  const server = createServer(async (request, response) => {
    response.setHeader("Content-Type", "application/json");
    const path = request.url?.includes("nested") ? "/workspace/owned-case" : request.url?.includes("foreign") ? "/workspace/sibling" : "/workspace";
    if (request.method === "PATCH") {
      let body = "";
      for await (const chunk of request) body += chunk;
      writes.push(JSON.parse(body));
    }
    response.end(JSON.stringify(request.url?.endsWith("/state") ? { values: { engagement_name: "owned-case", workspace_path: path } } : { thread_id: request.url?.split("/").pop(), updated_at: "2026-10-25", metadata: { engagement_name: "owned-case", assistantId: "decepticon", workspace_path: path } }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "owned-case");
  vi.stubEnv("DECEPTICON_WORKSPACE_PATH", "/host-view/owned-case");
  vi.stubEnv("DECEPTICON_RUNTIME_WORKSPACE_PATH", "/workspace");
  try {
    const { validateThread, readThreadSnapshot, saveThread } = await import("./threadStore.js");
    expect((await validateThread("canonical")).workspacePath).toBe("/workspace");
    await expect(readThreadSnapshot("canonical")).resolves.toBeTruthy();
    // A session bound to another path is refused, even under the same engagement.
    await expect(validateThread("nested")).rejects.toThrow("different engagement or workspace");
    await expect(validateThread("foreign")).rejects.toThrow("different engagement or workspace");
    await saveThread("canonical", "decepticon", "new");
    expect(writes.map(write => (write.metadata as Record<string, unknown>).workspace_path)).toEqual(["/workspace"]);
    vi.stubEnv("DECEPTICON_ENGAGEMENT", "sibling");
    await expect(validateThread("canonical")).rejects.toThrow("different engagement or workspace");
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("reopens a saved current intake thread after restart without adopting legacy intake", async () => {
  let metadata: Record<string, unknown> = { engagement_name: "owned", workspace_path: "/workspace", assistantId: "decepticon_intake", title: "Scope interview" };
  const server = createServer(async (request, response) => {
    response.setHeader("Content-Type", "application/json");
    if (request.method === "PATCH") {
      let body = "";
      for await (const chunk of request) body += chunk;
      metadata = { ...metadata, ...JSON.parse(body).metadata };
    }
    response.end(JSON.stringify({
      thread_id: request.url?.includes("legacy-intake") ? "legacy-intake" : "current-intake",
      updated_at: "2026-12-16T00:00:00Z",
      metadata: request.url?.includes("legacy-intake") ? { decepticon_assistant: "decepticon_intake" } : metadata,
    }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "owned");
  vi.stubEnv("DECEPTICON_RUNTIME_WORKSPACE_PATH", "/workspace");
  try {
    const initial = await import("./threadStore.js");
    await initial.saveThread("current-intake", "decepticon_intake", "Scope interview");
    vi.resetModules();
    const restarted = await import("./threadStore.js");
    await expect(restarted.validateThread("current-intake")).resolves.toMatchObject({
      assistantId: "decepticon_intake", engagementName: "owned", workspacePath: "/workspace",
    });
    await expect(restarted.claimLegacyThread("legacy-intake")).rejects.toThrow("no supported assistant");
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("rejects a different session before returning data or updating legacy metadata", async () => {
  let id = "other";
  let legacy = false;
  let checkpoint: unknown = null;
  let parent: unknown = null;
  let revisions: Record<string, unknown> = {};
  let values: unknown = { title: "비공개 🔒" };
  let writes = 0;
  let reads = 0;
  const server = createServer((request, response) => {
    response.setHeader("Content-Type", "application/json");
    if (request.method === "PATCH") writes++;
    if (request.url?.endsWith("/state")) {
      reads++;
      response.end(JSON.stringify({ ...revisions, checkpoint, parent_checkpoint: parent, values }));
      return;
    }
    response.end(JSON.stringify({
      thread_id: id,
      metadata: { assistantId: "soundwave", engagement_name: legacy ? undefined : "A" },
    }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  try {
    const { readThreadSnapshot, claimLegacyThread } = await import("./threadStore.js");
    await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
    legacy = true;
    await expect(claimLegacyThread("saved")).rejects.toThrow("Session identity mismatch");
    expect(reads).toBe(0);
    id = "saved";
    checkpoint = { thread_id: "other" };
    await expect(claimLegacyThread("saved")).rejects.toThrow("Session identity mismatch");
    expect(writes).toBe(0);
    legacy = false;
    await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
    checkpoint = { checkpoint_id: "unbound" };
    await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
    checkpoint = { thread_id: "saved" };
    parent = { thread_id: "other" };
    await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
    parent = null;
    await expect(readThreadSnapshot("saved")).resolves.toMatchObject({ values: { title: "비공개 🔒" } });
    checkpoint = null;
    await expect(readThreadSnapshot("saved")).resolves.toBeTruthy();
    revisions = { checkpoint_id: null, parent_checkpoint_id: null };
    await expect(readThreadSnapshot("saved")).resolves.toBeTruthy();
    revisions = { checkpoint_id: "c" };
    await expect(readThreadSnapshot("saved")).resolves.toBeTruthy();
    checkpoint = { thread_id: "saved", checkpoint_id: "c" };
    parent = { thread_id: "saved", checkpoint_id: "p" };
    revisions = {};
    await expect(readThreadSnapshot("saved")).resolves.toBeTruthy();
    revisions = { checkpoint_id: "c", parent_checkpoint_id: "p" };
    await expect(readThreadSnapshot("saved")).resolves.toBeTruthy();
    for (revisions of [
      { checkpoint_id: "other" }, { parent_checkpoint_id: "other" },
      { checkpoint_id: " " }, { parent_checkpoint_id: 42 },
    ]) {
      await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
      legacy = true;
      await expect(claimLegacyThread("saved")).rejects.toThrow("Session identity mismatch");
      legacy = false;
    }
    expect(writes).toBe(0);
    revisions = {};
    checkpoint = { thread_id: "saved", checkpoint_id: "" };
    await expect(readThreadSnapshot("saved")).rejects.toThrow("Session identity mismatch");
    checkpoint = null;
    parent = null;
    values = {};
    await expect(readThreadSnapshot("saved")).resolves.toMatchObject({ values: {} });
    for (values of [undefined, null, [], { messages: [null] }]) {
      legacy = false;
      await expect(readThreadSnapshot("saved")).rejects.toThrow("Invalid saved");
      legacy = true;
      await expect(claimLegacyThread("saved")).rejects.toThrow("Invalid saved");
      expect(writes).toBe(0);
    }
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it.each([
  ["foreign workspace", { workspace_path: "/other" }, {}],
  ["malformed workspace", { workspace_path: ["/workspace"] }, {}],
  ["malformed engagement", { engagement_name: false }, {}],
  ["coerced checkpoint path", {}, { workspace_path: ["/workspace"] }],
  ["malformed checkpoint engagement", {}, { engagement_name: false }],
  ["malformed checkpoint workspace", {}, { workspace_path: 0 }],
  ["matching", { workspace_path: "/workspace" }, { workspace_path: "/workspace" }],
] as const)("protects legacy metadata during adoption: %s", async (name, fields, values) => {
  const title = "대화 📚".repeat(60);
  let metadata: Record<string, unknown> = { assistantId: "soundwave", title, ...fields };
  const writes: Record<string, unknown>[] = [];
  let reads = 0;
  const server = createServer(async (request, response) => {
    response.setHeader("Content-Type", "application/json");
    if (request.url?.endsWith("/state")) {
      reads++;
      response.end(JSON.stringify({ values }));
      return;
    }
    if (request.method === "PATCH") {
      let body = "";
      for await (const chunk of request) body += chunk;
      const patch = JSON.parse(body).metadata;
      writes.push(patch);
      metadata = { ...metadata, ...patch };
    }
    response.end(JSON.stringify({ thread_id: "legacy", metadata, updated_at: "2026-12-30" }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  vi.stubEnv("DECEPTICON_RUNTIME_WORKSPACE_PATH", "/workspace");
  try {
    const { claimLegacyThread } = await import("./threadStore.js");
    if (name === "matching") {
      const adopted = await claimLegacyThread("legacy");
      expect(adopted.title).toBe(title);
      expect(writes).toEqual([{ engagement_name: "A", workspace_path: "/workspace", assistantId: "soundwave" }]);
      expect(await claimLegacyThread("legacy")).toEqual(adopted);
      expect(writes).toHaveLength(1);
    } else {
      await expect(claimLegacyThread("legacy")).rejects.toThrow(/workspace|engagement|scope/i);
      expect(writes).toHaveLength(0);
      if (Object.keys(fields).length) expect(reads).toBe(0);
    }
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("checks session page boundaries against the HTTP response before returning any history", async () => {
  const offsets: number[] = [];
  let firstSize = 100;
  let next: string | undefined = "100";
  let total = "101";
  let tail = 2;
  let denyTail = false;
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const { offset } = JSON.parse(body);
    offsets.push(offset);
    if (offset && denyTail) {
      response.writeHead(403, { "Content-Type": "application/json" });
      response.end(JSON.stringify({ detail: "History access revoked" }));
      return;
    }
    response.setHeader("Content-Type", "application/json");
    response.setHeader("X-Pagination-Total", offset ? String(100 + tail) : total);
    if (!offset && next !== undefined) response.setHeader("X-Pagination-Next", next);
    response.end(JSON.stringify(Array.from({ length: offset ? tail + 1 : firstSize }, (_, i) => ({
      thread_id: String(offset + i), metadata: { engagement_name: "A", title: "기록 🔒" },
    }))));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  try {
    const { listThreads } = await import("./threadStore.js");
    // The first total is a lower bound, not the final count.
    expect(await listThreads()).toHaveLength(102);
    expect(offsets.splice(0)).toEqual([0, 99]);
    denyTail = true;
    await expect(listThreads()).rejects.toThrow("History access revoked");
    denyTail = false;
    firstSize = 99;
    await expect(listThreads()).rejects.toThrow("Invalid session page");
    firstSize = 101;
    await expect(listThreads()).rejects.toThrow("Invalid session page");
    firstSize = 100;
    for (next of ["99", "101", "1e2", "100, 100"]) {
      await expect(listThreads()).rejects.toThrow("Invalid session page");
    }
    next = "100";
    tail = 0;
    await expect(listThreads()).rejects.toThrow("Invalid session page");
    next = undefined;
    for (total of ["99", "-1", "9007199254740992"]) {
      await expect(listThreads()).rejects.toThrow("Invalid session page");
    }
    total = "100";
    offsets.length = 0;
    expect(await listThreads()).toHaveLength(100);
    expect(offsets).toEqual([0]);
    await expect(listThreads({ limit: 1 })).rejects.toThrow("Invalid session page");
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it.each([
  ["title before confirmation", { title: "다른 대화" }, true],
  ["assistant before confirmation", { assistantId: "autobot" }, true],
  ["revision before confirmation", { updated_at: "2027-01-02" }, true],
  ["workspace during state read", { workspace_path: "/other" }, false],
  ["engagement during state read", { engagement_name: "B" }, false],
  ["assistant during state read", { assistantId: "autobot" }, false],
  ["revision during state read", { updated_at: "2027-01-02" }, false],
] as const)("does not write after a legacy conversation changes: %s", async (_, change, before) => {
  let reads = 0;
  let writes = 0;
  let changed = false;
  const server = createServer((request, response) => {
    response.setHeader("Content-Type", "application/json");
    if (request.method === "PATCH") writes++;
    if (request.url?.endsWith("/state")) {
      reads++;
      changed = true;
      response.end(JSON.stringify({ values: {} }));
      return;
    }
    const { updated_at, ...metadata } = {
      title: "대화 📚", assistantId: "soundwave", updated_at: "2027-01-01",
      ...(changed ? change : {}),
    };
    const thread = { thread_id: "legacy", updated_at, metadata };
    response.end(JSON.stringify(request.url?.endsWith("/search") ? [thread] : thread));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  try {
    const { listThreads, claimLegacyThread } = await import("./threadStore.js");
    const [selected] = await listThreads({ scope: "legacy" });
    expect(selected?.title).toBe("대화 📚");
    changed = before;
    await expect(claimLegacyThread("legacy", selected)).rejects.toThrow("Session changed");
    expect(reads).toBe(before ? 0 : 1);
    expect(writes).toBe(0);
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it.each([
  ["matching", '"v1"', '"v1"', 200],
  ["conflict", '"v1"', '"v1"', 412],
  ["different", '"v1"', '"v2"', 200],
  ["lost", '"v1"', undefined, 200],
  ["appeared", undefined, '"v1"', 200],
  ["weak", 'W/"v1"', 'W/"v1"', 200],
  ["wildcard", "*", "*", 200],
  ["multiple", '"v1", "v2"', '"v1", "v2"', 200],
] as const)("binds a legacy link to its reviewed version: %s", async (name, first, second, status) => {
  const conditions: (string | undefined)[] = [];
  let reads = 0;
  let linked = false;
  const server = createServer((request, response) => {
    response.setHeader("Content-Type", "application/json");
    if (request.method === "PATCH") {
      conditions.push(request.headers["if-match"]);
      if (status === 412) {
        response.writeHead(412).end(JSON.stringify({ detail: "private title" }));
        return;
      }
      linked = true;
    } else if (request.url?.endsWith("/state")) {
      response.setHeader("ETag", '"checkpoint"');
      response.end(JSON.stringify({ values: {} }));
      return;
    } else {
      const tag = reads++ === 0 ? first : second;
      if (tag) response.setHeader("ETag", tag);
    }
    response.end(JSON.stringify({
      thread_id: "legacy", updated_at: "2027-01-01",
      metadata: { assistantId: "soundwave", engagement_name: linked ? "A" : undefined },
    }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  vi.stubEnv("DECEPTICON_ENGAGEMENT", "A");
  try {
    const { claimLegacyThread } = await import("./threadStore.js");
    if (name === "matching") {
      await expect(claimLegacyThread("legacy")).resolves.toMatchObject({ engagementName: "A" });
    } else {
      await expect(claimLegacyThread("legacy")).rejects.toThrow(/^Session changed\. Refresh the list and review it again\.$/);
      expect(linked).toBe(false);
    }
    expect(conditions).toEqual(name === "matching" || name === "conflict" ? ['"v1"'] : []);
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});

it("rejects a shifted session boundary even when IDs are unique and totals still fit", async () => {
  const rows = Array.from({ length: 205 }, (_, i) => ({
    thread_id: String(i), updated_at: "2026-10-17", metadata: { title: "같은 제목" },
  }));
  const offsets: number[] = [];
  let change = "remove";
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const { offset, limit } = JSON.parse(body);
    offsets.push(offset);
    const current = change === "unmarked" ? rows.slice(0, 100)
      : offset && change === "remove" ? rows.slice(1) : rows;
    const page = current.slice(offset, offset + limit);
    if (offset && change === "edit") {
      page[0] = { ...page[0], metadata: { title: "private-marker" } };
    }
    const end = offset + page.length;
    response.setHeader("Content-Type", "application/json");
    if (change !== "unmarked") {
      response.setHeader("X-Pagination-Total", String(Math.min(end + 1, current.length)));
      if (end < current.length) response.setHeader("X-Pagination-Next", String(end));
    }
    response.end(JSON.stringify(page));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (!address || typeof address === "string") throw new TypeError("Expected TCP port");
  vi.resetModules();
  vi.stubEnv("DECEPTICON_API_URL", `http://127.0.0.1:${address.port}`);
  try {
    const { listThreads } = await import("./threadStore.js");
    for (change of ["remove", "edit"]) {
      await expect(listThreads({ scope: "all" })).rejects.toThrow("Invalid session page");
      expect(offsets.splice(0)).toEqual([0, 99]);
    }
    change = "none";
    expect((await listThreads({ scope: "legacy" })).map(row => row.threadId)).toEqual(rows.map(row => row.thread_id));
    expect(offsets.splice(0)).toEqual([0, 99, 198]);
    expect(await listThreads({ scope: "all", offset: 100, limit: 1 })).toMatchObject([{ threadId: "100" }]);
    expect(offsets.splice(0)).toEqual([100]);
    change = "unmarked";
    expect(await listThreads({ scope: "all" })).toHaveLength(100);
    expect(offsets).toEqual([0, 99]);
  } finally {
    vi.unstubAllEnvs();
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
});
