// @vitest-environment jsdom
import React from "react";
import { createServer, type Server, type ServerResponse } from "node:http";
import { transferableAbortController } from "node:util";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { useAgent as UseAgentHook } from "./useAgent.js";
import type { useGlobalKeybindings as UseGlobalKeybindingsHook } from "./useGlobalKeybindings.js";
import type { AppStateProvider as AppStateProviderComponent } from "../state/AppState.js";

const ackOnly = "Cancellation request acknowledged. Background activity may still be running.";

const keys = vi.hoisted<{ handler: null | ((input: string, key: Record<string, boolean>) => void) }>(() => ({ handler: null }));
vi.mock("ink", () => ({ useInput: (handler: typeof keys.handler) => { keys.handler = handler; } }));
vi.mock("../utils/threadStore.js", () => ({
  threadMetadata: () => ({}),
  touchThread: vi.fn(async () => {}),
  loadThreadByIndex: vi.fn(async () => null),
  listThreads: vi.fn(async () => []),
  validateThread: vi.fn(),
}));
vi.mock("../commands/rolePurpose.js", () => ({ rolePurpose: vi.fn(async () => "planning") }));
vi.mock("../commands/assistantGraph.js", () => ({ assistantGraphRegistered: vi.fn(async () => true) }));
vi.mock("../commands/planMode.js", () => ({ assertRedApproved: vi.fn(async () => {}) }));

interface StreamRequest {
  readonly response: ServerResponse;
  readonly threadId: string;
  readonly body: { command?: { resume?: unknown }; input?: { messages?: unknown[] } };
}
interface ControlRequest {
  readonly response: ServerResponse;
  readonly threadId: string;
  readonly runId: string;
  readonly action: string | null;
  readonly wait: string | null;
}

let useAgent: typeof UseAgentHook;
let useGlobalKeybindings: typeof UseGlobalKeybindingsHook;
let AppStateProvider: typeof AppStateProviderComponent;
let server: Server;
let apiUrl: string;
let streams: StreamRequest[];
let controls: ControlRequest[];
let unexpected: string[];

function emit(stream: StreamRequest, event: string, data: unknown): void {
  stream.response.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
}
function acknowledge(control: ControlRequest, status = 204): void {
  if (status === 204) control.response.writeHead(status).end();
  else control.response.writeHead(status, { "Content-Type": "application/json" }).end(JSON.stringify({ message: "control rejected" }));
}
function ctrlC(): void {
  act(() => { keys.handler?.("c", { ctrl: true }); });
}
function mountAgent() {
  const onExit = vi.fn();
  const wrapper = ({ children }: { readonly children: React.ReactNode }) => <AppStateProvider>{children}</AppStateProvider>;
  const hook = renderHook(() => {
    const agent = useAgent({ apiUrl, resumeThread: false });
    useGlobalKeybindings({
      onInterrupt: agent.interrupt,
      onCancel: agent.cancel,
      onRetryCancel: agent.retryCancel,
      onExit,
      onClearQueue: agent.clearQueuedMessage,
      addSystemEvent: agent.addSystemEvent,
      runState: agent.runState,
      hasQueuedMessage: agent.queuedMessage !== null,
    });
    return agent;
  }, { wrapper });
  act(() => hook.result.current.submit("local lifecycle fixture"));
  return { ...hook, onExit };
}

// Real SDK, HTTP cancellation acknowledgments and SSE; only Ink's keyboard
// callback and unrelated assistant/storage prerequisites are replaced.
describe("keyboard-to-agent run control over loopback", () => {
  beforeEach(async () => {
    vi.resetModules();
    vi.clearAllMocks();
    keys.handler = null;
    vi.stubEnv("DECEPTICON_ASSISTANT_ID", "soundwave");
    vi.stubEnv("DECEPTICON_THREAD_ID", "");
    vi.stubEnv("DECEPTICON_RESUME_LATEST", "false");
    vi.stubEnv("DECEPTICON_WORKSPACE_PATH", "/fixture");
    vi.stubEnv("DECEPTICON_ENGAGEMENT", "");
    vi.stubEnv("DECEPTICON_TARGET", "");
    vi.stubEnv("LANGGRAPH_API_KEY", "");
    vi.stubEnv("LANGSMITH_API_KEY", "");
    vi.stubEnv("LANGCHAIN_API_KEY", "");
    // Native fetch cannot consume jsdom AbortSignals. Keep the actual SDK and
    // network path by using Node's controller for this loopback fixture.
    const controller = transferableAbortController();
    vi.stubGlobal("AbortController", controller.constructor);
    vi.stubGlobal("AbortSignal", controller.signal.constructor);
    vi.spyOn(Date, "now").mockReturnValue(1000);
    streams = [];
    controls = [];
    unexpected = [];
    server = createServer(async (request, response) => {
      const url = new URL(request.url ?? "/", "http://127.0.0.1");
      let body = "";
      for await (const chunk of request) body += chunk;
      if (request.method === "POST" && url.pathname === "/threads") {
        response.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ thread_id: "fixture-thread" }));
        return;
      }
      const stream = /^\/threads\/([^/]+)\/runs\/stream$/.exec(url.pathname);
      if (request.method === "POST" && stream) {
        response.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });
        response.flushHeaders();
        streams.push({ response, threadId: stream[1]!, body: JSON.parse(body) as StreamRequest["body"] });
        return;
      }
      const control = /^\/threads\/([^/]+)\/runs\/([^/]+)\/cancel$/.exec(url.pathname);
      if (request.method === "POST" && control) {
        controls.push({ response, threadId: control[1]!, runId: control[2]!, action: url.searchParams.get("action"), wait: url.searchParams.get("wait") });
        return;
      }
      if (request.method === "GET" && url.pathname === "/threads/fixture-thread/state") {
        response.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ values: { messages: [] } }));
        return;
      }
      unexpected.push(`${request.method} ${url.pathname}`);
      response.writeHead(404).end();
    });
    const listening = Promise.withResolvers<void>();
    server.listen(0, "127.0.0.1", listening.resolve);
    await listening.promise;
    const address = server.address();
    if (!address || typeof address === "string") throw new TypeError("Expected loopback listener");
    apiUrl = `http://127.0.0.1:${address.port}`;
    vi.stubEnv("DECEPTICON_API_URL", apiUrl);
    // Each test must load the hook after its launch environment is set; the
    // initial assistant is captured at module evaluation. Reload the keyboard
    // hook and provider together so they share the same fresh context.
    ({ useAgent } = await import("./useAgent.js"));
    ({ useGlobalKeybindings } = await import("./useGlobalKeybindings.js"));
    ({ AppStateProvider } = await import("../state/AppState.js"));
  });

  afterEach(async () => {
    for (const control of controls) {
      if (!control.response.writableEnded) acknowledge(control, 400);
    }
    cleanup();
    server.closeAllConnections();
    const closed = Promise.withResolvers<void>();
    server.close(() => closed.resolve());
    await closed.promise;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.unstubAllEnvs();
    expect(unexpected).toEqual([]);
  });

  it("hard cancels the same dispatched run when double Ctrl+C precedes metadata", async () => {
    const { result, onExit } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    act(() => result.current.enqueue("must not restart"));
    ctrlC();
    ctrlC();
    expect(controls).toEqual([]);
    expect(result.current.queuedMessages).toEqual([]);
    expect(result.current.events.some(event => event.content === ackOnly)).toBe(false);
    act(() => { result.current.submit("blocked while cancelling"); result.current.resume(); result.current.answerQuestion("blocked"); });
    await act(async () => { expect(await result.current.selectAssistant("decepticon")).toBe(false); });
    emit(streams[0]!, "values", { messages: [{ type: "ai", content: "discarded before metadata" }] });
    emit(streams[0]!, "metadata", { run_id: "delayed-run" });
    await waitFor(() => expect(controls).toHaveLength(1));
    expect(controls[0]).toMatchObject({ threadId: "fixture-thread", runId: "delayed-run", action: "rollback", wait: "1" });
    expect(result.current.events.some(event => event.content === ackOnly)).toBe(false);
    acknowledge(controls[0]!);
    await waitFor(() => expect(result.current.events.some(event => event.content === ackOnly)).toBe(true));
    // Acknowledgement precedes the last server event and cannot prove termination.
    expect(result.current.events.some(event => event.content === "Cancelled.")).toBe(false);
    emit(streams[0]!, "values", { messages: [{ type: "ai", content: "discarded late completion" }] });
    streams[0]!.response.end();
    act(() => result.current.resume());
    expect(result.current.runState).toBe("idle");
    expect(result.current.error).toBeNull();
    expect(result.current.events.some(event => /discarded|^Paused\.|^Could not pause:/.test(event.content))).toBe(false);
    expect(streams).toHaveLength(1);
    expect(onExit).not.toHaveBeenCalled();
  });

  it.each([204, 400])("keeps hard cancellation final after a delayed pause response (%s)", async status => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "ack-run" });
    // A visible stream event proves the metadata preceding it was consumed.
    emit(streams[0]!, "messages/partial", [{ type: "ai", id: "draft", content: "working" }]);
    await waitFor(() => expect(result.current.streamingText).toBe("working"));
    act(() => result.current.enqueue("must not restart"));
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(2));
    expect(controls.map(control => [control.threadId, control.runId, control.action, control.wait])).toEqual([
      ["fixture-thread", "ack-run", "interrupt", "1"],
      ["fixture-thread", "ack-run", "rollback", "1"],
    ]);
    acknowledge(controls[0]!, status);
    emit(streams[0]!, "values", { messages: [{ type: "ai", content: "late completion" }] });
    streams[0]!.response.end();
    expect(result.current.events.some(event => event.content === ackOnly)).toBe(false);
    acknowledge(controls[1]!);
    await waitFor(() => expect(result.current.events.some(event => event.content === ackOnly)).toBe(true));
    act(() => result.current.resume());
    expect(result.current).toMatchObject({ runState: "idle", error: null, activeQuestion: null, streamingText: "", queuedMessages: [] });
    expect(result.current.events.some(event => /late completion|^Paused\.|^Could not pause:/.test(event.content))).toBe(false);
    expect(streams).toHaveLength(1);
  });

  it("retains the run identity and cancellation shortcut when SSE ends before the pause acknowledgment", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "ended-before-ack" });
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    emit(streams[0]!, "values", { messages: [{ type: "ai", content: "completion while pausing" }] });
    streams[0]!.response.end();
    await waitFor(() => expect(result.current.events.some(event => event.content === "completion while pausing")).toBe(true));
    expect(result.current.runState).toBe("streaming");
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(2));
    expect(controls[1]).toMatchObject({ runId: "ended-before-ack", action: "rollback", wait: "1" });
    acknowledge(controls[0]!);
    acknowledge(controls[1]!);
    await waitFor(() => expect(result.current.events.some(event => event.content === ackOnly)).toBe(true));
    expect(result.current).toMatchObject({ runState: "idle", error: null });
    expect(result.current.events.some(event => /^Paused\./.test(event.content))).toBe(false);
    expect(streams).toHaveLength(1);
  });

  it("reports a rejected pause without claiming a pause or stopping the active stream", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "rejected-pause" });
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    acknowledge(controls[0]!, 400);
    await waitFor(() => expect(result.current.error).toMatch(/^Could not pause:/));
    expect(result.current.runState).toBe("streaming");
    expect(result.current.events.some(event => /^(Paused\.|Cancelled\.)/.test(event.content))).toBe(false);
    emit(streams[0]!, "values", { messages: [{ type: "ai", content: "normal completion after rejection" }] });
    streams[0]!.response.end();
    await waitFor(() => expect(result.current.events.some(event => event.content === "normal completion after rejection")).toBe(true));
    await waitFor(() => expect(result.current.runState).toBe("idle"));
  });

  it("does not report server cancellation when rollback is rejected", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "rejected-rollback" });
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(2));
    acknowledge(controls[0]!);
    acknowledge(controls[1]!, 400);
    await waitFor(() => expect(result.current.error).toMatch(/server cancellation could not be confirmed:.*The run may still be active\./));
    expect(result.current.events.some(event => event.content === ackOnly)).toBe(false);
    expect(result.current.runState).toBe("idle");
  });

  it("retries only the rejected rollback and exits normally after acknowledgement", async () => {
    const { result, onExit } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    ctrlC();
    ctrlC();
    emit(streams[0]!, "metadata", { run_id: "retry-run" });
    await waitFor(() => expect(controls).toHaveLength(1));
    acknowledge(controls[0]!, 400);
    await waitFor(() => expect(result.current.error).toContain("retry"));
    ctrlC();
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(2));
    expect(controls[1]).toMatchObject({ threadId: "fixture-thread", runId: "retry-run", action: "rollback", wait: "1" });
    expect(onExit).not.toHaveBeenCalled();
    acknowledge(controls[1]!);
    await waitFor(() => expect(result.current.events.some(event => event.content === ackOnly)).toBe(true));
    expect(result.current.error).toBeNull();
    ctrlC();
    expect(onExit).toHaveBeenCalledOnce();
    expect(controls).toHaveLength(2);
  });

  it("does not retry a stale rollback after a new stream starts", async () => {
    const { result, onExit } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    ctrlC();
    ctrlC();
    emit(streams[0]!, "metadata", { run_id: "previous-run" });
    await waitFor(() => expect(controls).toHaveLength(1));
    acknowledge(controls[0]!, 400);
    await waitFor(() => expect(result.current.error).toContain("retry"));
    act(() => result.current.submit("new local fixture"));
    await waitFor(() => expect(streams).toHaveLength(2));
    emit(streams[1]!, "metadata", { run_id: "next-run" });
    emit(streams[1]!, "values", { messages: [{ type: "ai", content: "done" }] });
    streams[1]!.response.end();
    await waitFor(() => expect(result.current.runState).toBe("idle"));
    ctrlC();
    expect(onExit).toHaveBeenCalledOnce();
    expect(controls).toHaveLength(1);
  });

  it("reports an unidentified ended stream without claiming server cancellation", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    ctrlC();
    ctrlC();
    streams[0]!.response.end();
    await waitFor(() => expect(result.current.error).toContain("No run ID was received."));
    expect(result.current.error).not.toContain("Ctrl+C to retry");
    expect(controls).toEqual([]);
    expect(result.current.events.some(event => event.content === ackOnly)).toBe(false);
    expect(result.current.runState).toBe("idle");
  });

  it("normally pauses with one Ctrl+C and resumes on the same thread", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "paused-run" });
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    expect(result.current.runState).toBe("streaming");
    expect(controls[0]).toMatchObject({ runId: "paused-run", action: "interrupt", wait: "1" });
    acknowledge(controls[0]!);
    await waitFor(() => expect(result.current.runState).toBe("paused"));
    act(() => result.current.resume("operator feedback"));
    await waitFor(() => expect(streams).toHaveLength(2));
    expect(streams[1]).toMatchObject({ threadId: "fixture-thread", body: { command: { resume: "operator feedback" } } });
    emit(streams[1]!, "metadata", { run_id: "resumed-run" });
    emit(streams[1]!, "values", { messages: [{ type: "ai", content: "resumed completion" }] });
    streams[1]!.response.end();
    await waitFor(() => expect(result.current.runState).toBe("idle"));
    expect(result.current.events.some(event => event.content === "resumed completion")).toBe(true);
    expect(controls).toHaveLength(1);
  });

  it("does not cancel an old checkpoint when a resumed run has not sent metadata", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "old-checkpoint-run" });
    ctrlC();
    await waitFor(() => expect(controls).toHaveLength(1));
    acknowledge(controls[0]!);
    await waitFor(() => expect(result.current.runState).toBe("paused"));
    act(() => result.current.resume());
    await waitFor(() => expect(streams).toHaveLength(2));
    vi.mocked(Date.now).mockReturnValue(2000);
    ctrlC();
    ctrlC();
    emit(streams[1]!, "metadata", { run_id: "new-resumed-run" });
    await waitFor(() => expect(controls).toHaveLength(2));
    expect(controls[1]).toMatchObject({ runId: "new-resumed-run", action: "rollback", wait: "1" });
    acknowledge(controls[1]!);
    await waitFor(() => expect(result.current.events.some(event => event.content === ackOnly)).toBe(true));
    expect(result.current.runState).toBe("idle");
  });

  it("keeps mode switching serialized and its queued message intact during double Ctrl+C", async () => {
    const { result } = mountAgent();
    await waitFor(() => expect(streams).toHaveLength(1));
    emit(streams[0]!, "metadata", { run_id: "switch-run" });
    act(() => result.current.enqueue("belongs to original mode"));
    let switching: Promise<boolean> = Promise.resolve(false);
    act(() => { switching = result.current.selectAssistant("decepticon"); });
    await waitFor(() => expect(controls).toHaveLength(1));
    ctrlC();
    ctrlC();
    await act(async () => { expect(await result.current.selectAssistant("autobot")).toBe(false); });
    expect(result.current.assistantId).toBe("soundwave");
    expect(result.current.queuedMessages).toEqual(["belongs to original mode"]);
    expect(controls).toHaveLength(1);
    acknowledge(controls[0]!);
    await act(async () => { expect(await switching).toBe(true); });
    await act(async () => { expect(await result.current.selectAssistant("soundwave")).toBe(true); });
    expect(result.current).toMatchObject({ assistantId: "soundwave", runState: "paused", queuedMessages: ["belongs to original mode"] });
    expect(controls.map(control => control.action)).toEqual(["interrupt"]);
    expect(streams).toHaveLength(1);
  });
});
