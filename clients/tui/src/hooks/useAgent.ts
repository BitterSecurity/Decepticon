import { runtimeWorkspace } from "../utils/runtimeWorkspace.js";
/**
 * useAgent — LangGraph SDK streaming hook for Ink.
 *
 * Uses stream_mode="values" (full state snapshots) and diffs the messages
 * array to detect new entries — the same approach as Python StreamingEngine.
 *
 * Also subscribes to stream_mode="custom" for sub-agent events emitted by
 * StreamingRunnable via get_stream_writer(). This enables real-time visibility
 * into sub-agent tool calls, bash execution, and AI reasoning.
 *
 * Supports three run lifecycle operations:
 * - interrupt(): Pause at checkpoint (Ctrl+C single press) — state preserved
 * - cancel(): Hard abort (Ctrl+C double press, or from paused) — state lost
 * - resume(): Continue from pause point with optional feedback
 */

import { useState, useCallback, useRef, useEffect } from "react";
import { z } from "zod";
import { Client } from "@langchain/langgraph-sdk";
import { threadMetadata, touchThread, loadThreadByIndex, validateThread, checkSavedState, listThreads } from "../utils/threadStore.js";
import type { ActiveQuestion, AgentEvent, AskUserOption } from "../types.js";
import {
  type SubagentCustomEvent,
  STREAM_OPTIONS,
  extractText,
  stripResultTags,
} from "@decepticon/streaming";
import { getModelOverride } from "../commands/modelOverride.js";
import { getAssistantOverride, setAssistantOverride } from "../commands/assistantOverride.js";
import { restoredQuestion } from "../utils/sessionQuestion.js";
import { blueMonitorReady } from "../commands/blue.js";
import { assistantGraphRegistered } from "../commands/assistantGraph.js";
import { apiAuthHeaders, quantumClientConfig } from "../utils/apiAuth.js";
import { rolePurpose, type RolePurpose } from "../commands/rolePurpose.js";
import { assertRedApproved } from "../commands/planMode.js";
import { readRunControls, runControlInput, runtimeEvent, type RuntimeStatus } from "../utils/runControls.js";
import { recoverStream } from "../utils/streamRecovery.js";
import { LiveMessageText } from "../utils/liveMessageText.js";

function workflowSetting(name: string, version = false): string | undefined {
  const value = process.env[name];
  if (!value) return undefined;
  const pattern = version ? /^[A-Za-z0-9][A-Za-z0-9._+-]{0,127}$/ : /^[a-z][a-z0-9_-]{0,127}$/;
  if (!pattern.test(value)) throw new Error(`Invalid trusted workflow setting: ${name}.`);
  return value;
}

// Engagement/workspace/target configuration, read fresh on every submit,
// structured-answer and resume request so all three agree on the same
// runtime workspace defaults — a stale copy on any one path can resume a
// planning interview against the wrong workspace (#973). Non-intake model
// selection uses the declared `model_override` graph input channel so it
// survives checkpointing.
function buildConfigurable(purpose: RolePurpose, workspacePath: string): Record<string, unknown> | undefined {
  if (purpose === "intake") return undefined;
  readRunControls();
  const configurable: Record<string, unknown> = {};
  if (purpose === "planning") {
    if (process.env.DECEPTICON_PLANNING_WORKFLOW_VERSION && !process.env.DECEPTICON_PLANNING_WORKFLOW_ID) throw new Error("DECEPTICON_PLANNING_WORKFLOW_VERSION requires DECEPTICON_PLANNING_WORKFLOW_ID.");
    if (process.env.DECEPTICON_PLANNING_WORKFLOW_ID) configurable.planning_workflow_id = workflowSetting("DECEPTICON_PLANNING_WORKFLOW_ID");
    if (process.env.DECEPTICON_PLANNING_WORKFLOW_VERSION) configurable.planning_workflow_version = workflowSetting("DECEPTICON_PLANNING_WORKFLOW_VERSION", true);
  } else if (purpose === "execution") {
    if (process.env.DECEPTICON_WORKFLOW_VERSION && !process.env.DECEPTICON_WORKFLOW_ID) throw new Error("DECEPTICON_WORKFLOW_VERSION requires DECEPTICON_WORKFLOW_ID.");
    if (process.env.DECEPTICON_WORKFLOW_ID) configurable.workflow_id = workflowSetting("DECEPTICON_WORKFLOW_ID");
    if (process.env.DECEPTICON_WORKFLOW_VERSION) configurable.workflow_version = workflowSetting("DECEPTICON_WORKFLOW_VERSION", true);
  }
  const slug = process.env.DECEPTICON_ENGAGEMENT;
  if (slug) {
    configurable.engagement_name = slug;
    configurable.workspace_path = workspacePath;
  }
  const targetValue = process.env.DECEPTICON_TARGET;
  if (targetValue) {
    configurable.target_value = targetValue;
    configurable.target_type = process.env.DECEPTICON_TARGET_TYPE ?? "";
    configurable.authorization_confirmed =
      process.env.DECEPTICON_AUTHORIZATION_CONFIRMED === "true";
  }
  return Object.keys(configurable).length > 0 ? configurable : undefined;
}

interface LangChainMessage {
  created_at?: unknown;
  type: string; // "human", "ai", "tool"
  additional_kwargs?: Record<string, unknown>;
  id?: string;
  name?: string; // tool name (on ToolMessage)
  content: string | Array<{ type: string; text?: string }>;
  tool_calls?: Array<{
    id: string;
    name: string;
    args: Record<string, unknown>;
  }>;
  readonly invalid_tool_calls?: readonly unknown[];
  tool_call_id?: string;
  status?: string; // "success" | "error" on tool messages
  response_metadata?: {
    model_name?: string;
    model?: string;
    finish_reason?: string;
    stop_reason?: string;
    token_usage?: {
      completion_tokens?: number;
      prompt_tokens?: number;
      total_tokens?: number;
    };
  };
}

interface UseAgentOptions {
  apiUrl?: string;
  /** Load the previous thread from disk (--resume flag). */
  resumeThread?: boolean;
}

export interface PendingTool {
  name: string;
  args: Record<string, unknown>;
}

export interface StreamStats {
  startTime: number;
  totalTokens: number;
  promptTokens: number;
  completionTokens: number;
}

/** Agent run lifecycle state. */
export type RunState = "idle" | "connecting" | "streaming" | "paused";

interface UseAgentReturn {
  readonly isRestoring: boolean;
  submit: (message: string) => void;
  /** Pause the current run at checkpoint (Ctrl+C single). State preserved. */
  interrupt: () => Promise<void>;
  /** Hard cancel the current run (Ctrl+C double, or from paused). State lost. */
  cancel: () => void;
  retryCancel: () => boolean;
  /** Resume a paused run with optional operator feedback. */
  resume: (value?: string, restoreSession?: boolean) => void;
  /** Enqueue a message to auto-submit when current run completes. */
  enqueue: (message: string) => void;
  /** Clear the queued message. */
  clearQueuedMessage: () => void;
  events: AgentEvent[];
  /** Current run lifecycle state. */
  runState: RunState;
  /** Derived from runState for backward compatibility. */
  isStreaming: boolean;
  pendingTool: PendingTool | null;
  /** Live token-delta text from the "messages" stream mode; "" when idle. */
  streamingText: string;
  /** Budget usage from BudgetMiddleware's budget_warning event; null when idle. */
  budgetUsage: { spent: number; cap: number; pct: number } | null;
  runtimeStatus: RuntimeStatus | null;
  streamStats: StreamStats | null;
  /** Currently active agent name (e.g. "decepticon", "recon"). */
  activeAgent: string | null;
  /** Persistent assistant id ("soundwave" | "decepticon") — shown when no subagent is streaming. */
  assistantId: string;
  /** Queued message to auto-submit on completion. */
  queuedMessage: string | null;
  queuedMessages: readonly string[];
  threadId: string | null;
  removeQueuedMessage: (index: number) => void;
  editQueuedMessage: (index: number, message: string) => void;
  /** Pending operator question while a picker is awaiting an answer. */
  activeQuestion: ActiveQuestion | null;
  /** Submit a structured answer to the current ask_user_question prompt. */
  answerQuestion: (value: string | string[]) => void;
  error: string | null;
  clearEvents: () => void;
  /** Dismiss the current error banner (esc-to-dismiss). */
  clearError: () => void;
  addSystemEvent: (content: string) => void;
  selectAssistant: (assistantId: string, commit?: () => Promise<void>) => Promise<boolean>;
  mutateWorkspace: (commit: () => Promise<void>) => Promise<boolean>;
}

const INITIAL_ASSISTANT_ID =
  process.env.DECEPTICON_ASSISTANT_ID || "decepticon";
const SESSION_RESTORE_ERROR_PREFIX = "Session restore failed: ";
let _nextEventId = 0;

const messageDate = z.iso.datetime({ offset: true });

/** Build the whole transcript before replacing the current selection. */
function savedEvents(messages: readonly LangChainMessage[]): AgentEvent[] {
  // REPL sorts by display time. Equal keys preserve server order even with
  // missing, repeated or out-of-order creation times.
  const timestamp = Date.now();
  return messages.flatMap((message): AgentEvent[] => {
    if (message.additional_kwargs?.decepticon_internal === true ||
        (message.type !== "human" && message.type !== "ai")) return [];
    if (Array.isArray(message.content) && message.content.some(block =>
      typeof block !== "string" && (!block || typeof block !== "object" ||
        Array.isArray(block) || (block.text !== undefined && typeof block.text !== "string")))) {
      throw new Error("Invalid saved message block.");
    }
    const text = extractText(message.content);
    const content = message.type === "human" ? text : stripResultTags(text);
    if (!content) return [];
    const created = messageDate.safeParse(message.created_at ?? message.additional_kwargs?.created_at);
    return [{
      id: `evt-${++_nextEventId}`,
      timestamp,
      messageCreatedAt: created.success ? created.data : null,
      type: message.type === "human" ? "user" : "ai_message",
      content,
    }];
  });
}

/** Bound metadata and server acknowledgments, including SDK retries. */
async function runControlRequest<T>(
  request: (signal: AbortSignal) => Promise<T>,
  deadline: number,
  timeoutMessage: string,
  signal?: AbortSignal,
): Promise<T> {
  signal?.throwIfAborted();
  const controller = new AbortController();
  let timeout: ReturnType<typeof setTimeout> | undefined;
  let onAbort: (() => void) | undefined;
  try {
    const stopped = new Promise<never>((_resolve, reject) => {
      const stop = (reason: unknown) => { reject(reason); controller.abort(reason); };
      onAbort = () => stop(signal?.reason);
      signal?.addEventListener("abort", onAbort, { once: true });
      timeout = setTimeout(() => stop(new DOMException(timeoutMessage, "TimeoutError")), Math.max(0, deadline - performance.now()));
    });
    return await Promise.race([request(controller.signal), stopped]);
  } finally {
    clearTimeout(timeout);
    if (onAbort) signal?.removeEventListener("abort", onAbort);
  }
}

async function assertIntakeGraphRegistered(apiUrl: string): Promise<void> {
  let registered: boolean;
  try {
    registered = await assistantGraphRegistered("decepticon_intake", apiUrl);
  } catch (cause) {
    throw new Error("Could not verify Intake graph registration. Check the server and retry.", { cause });
  }
  if (!registered) {
    throw new Error("Intake graph (decepticon_intake) is not registered on this server. Connect to a Rust Quantum server with Intake support.");
  }
}

async function assertSavedAssistantAvailable(assistant: string, apiUrl: string): Promise<void> {
  if (assistant === "decepticon_intake") {
    await assertIntakeGraphRegistered(apiUrl);
    return;
  }
  if (assistant !== "autobot") return;

  let catalog: unknown;
  try {
    const response = await fetch(`${apiUrl}/assistants/search`, {
      method: "POST",
      headers: { "Content-Type": "application/json", ...apiAuthHeaders(apiUrl) },
      redirect: "manual",
      body: JSON.stringify({ graph_id: assistant, limit: 1 }),
      signal: AbortSignal.timeout(10_000),
    });
    if (!response.ok) throw new Error(`Assistant lookup failed (${response.status}).`);
    catalog = await response.json();
    if (!Array.isArray(catalog)) throw new Error("Invalid assistant catalog response.");
  } catch (cause) {
    throw new Error("Could not verify AutoBot availability. Check the server and retry /resume.", { cause });
  }
  if (!catalog.some((row: unknown) => typeof row === "object" && row !== null && "graph_id" in row && row.graph_id === assistant)) {
    throw new Error("AutoBot is unavailable. Connect to a server with AutoBot and retry /resume.");
  }
}

async function assertAssistantReady(assistant: string, apiUrl: string): Promise<RolePurpose> {
  if (assistant === "decepticon_intake") await assertIntakeGraphRegistered(apiUrl);
  const purpose = await rolePurpose(assistant, apiUrl);
  if (assistant === "decepticon_intake" && purpose !== "intake") {
    throw new Error("This server does not identify Decepticon Intake as an intake graph.");
  }
  if (assistant === "autobot") {
    if (purpose !== "observation") {
      throw new DOMException("AutoBot is unavailable as an observation assistant. Check the server and retry.", "NotAllowedError");
    }
    if (!(await blueMonitorReady())) {
      throw new DOMException("Blue sensor is unavailable. Use /blue status for host startup instructions.", "NotAllowedError");
    }
  }
  if (assistant === "autobot" && !(await assistantGraphRegistered(assistant, apiUrl))) {
    throw new DOMException("Blue graph (autobot) is not registered on this server. Install the optional AutoBot package or connect to a server with Blue support before sending in Blue mode.", "NotAllowedError");
  }
  if (purpose === "execution") await assertRedApproved();
  return purpose;
}

export function useAgent({
  apiUrl = process.env.DECEPTICON_API_URL || "http://localhost:2024",
  resumeThread = process.env.DECEPTICON_RESUME_LATEST === "true",
}: UseAgentOptions = {}): UseAgentReturn {
  const clientRef = useRef(new Client(quantumClientConfig(apiUrl)));
  // Thread ID priority: env var (from web terminal) > --resume flag > new thread
  const envThreadId = process.env.DECEPTICON_THREAD_ID || null;
  const threadIdRef = useRef<string | null>(null);
  const resumeInitialized = useRef(false);
  const eventsRef = useRef<AgentEvent[]>([]);
  const lastCountRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const runIdRef = useRef<string | null>(null);
  const switchingRef = useRef(false);
  const interruptRef = useRef<AbortController | null>(null);
  // A stopped local stream no longer owns the server handle. Keep a rejected
  // rollback separate from the active run so pause/resume cannot reuse it.
  const retryTargetRef = useRef<{ threadId: string; runId: string } | null>(null);
  const cancellingRef = useRef<{ stream: AbortController | null } | null>(null);
  const queueGenerationRef = useRef(0);
  const streamReadyRef = useRef<Promise<void> | null>(null);
  const streamReadyResolveRef = useRef<(() => void) | null>(null);
  const deferredCompletionRef = useRef<AbortController | null>(null);
  const queuedMessageRef = useRef<string[]>([]);

  useEffect(() => () => {
    abortRef.current?.abort();
  }, []);

  const [events, setEvents] = useState<AgentEvent[]>([]);
  const [runState, setRunState] = useState<RunState>("idle");
  const [pendingTool, setPendingTool] = useState<PendingTool | null>(null);
  const [streamingText, setStreamingText] = useState<string>("");
  const [streamStats, setStreamStats] = useState<StreamStats | null>(null);
  const [activeAgent, setActiveAgent] = useState<string | null>(null);
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeStatus | null>(null);

  // Budget usage from the BudgetMiddleware's budget_warning custom event.
  const [budgetUsage, setBudgetUsage] = useState<{spent: number; cap: number; pct: number} | null>(null);
  const [assistantId, setAssistantId] = useState<string>(INITIAL_ASSISTANT_ID);
  const [error, setError] = useState<string | null>(null);
  const [queuedMessages, setQueuedMessages] = useState<string[]>([]);
  const [activeQuestion, setActiveQuestion] = useState<ActiveQuestion | null>(null);

  // Ref for runState to avoid stale closures in async callbacks
  const runStateRef = useRef<RunState>(runState);
  runStateRef.current = runState;
  // Mirror activeQuestion so handleStreamComplete can check it without stale state.
  const activeQuestionRef = useRef<ActiveQuestion | null>(activeQuestion);
  activeQuestionRef.current = activeQuestion;
  // tool_call_ids the CLI has already shown a picker for. Dedupes the second
  // emission LangGraph fires when the ToolNode re-executes the tool body
  // after Command(resume=...).
  const askedQuestionIds = useRef<Set<string>>(new Set());
  const assistantIdRef = useRef<string>(INITIAL_ASSISTANT_ID);
  const threadAssistantRef = useRef<string>(INITIAL_ASSISTANT_ID);
  const workspaceRef = useRef(runtimeWorkspace());
  const modeSessionsRef = useRef(new Map<string, {
    threadId: string | null;
    workspacePath: string;
    events: AgentEvent[];
    lastCount: number;
    runState: RunState;
    runId: string | null;
    question: ActiveQuestion | null;
    askedIds: Set<string>;
    queued: string[];
  }>());

  // Derived for backward compatibility
  const isStreaming = runState === "streaming" || runState === "connecting";

  // Startup restoration is explicit and validated before a thread can be reused.
  const [restoring, setRestoring] = useState(Boolean(envThreadId || resumeThread));
  const restoringRef = useRef(restoring);
  const blueRestoreBlockedRef = useRef(false);
  useEffect(() => {
    if (resumeInitialized.current) return;
    resumeInitialized.current = true;
    let stopped = false;
    const restore = async () => {
      try {
        const candidate = envThreadId ?? (resumeThread ? (await loadThreadByIndex(0))?.threadId : undefined);
        if (!candidate) return;
        const saved = await validateThread(candidate);
        if (stopped) return;
        blueRestoreBlockedRef.current = saved.assistantId === "autobot";
        await assertSavedAssistantAvailable(saved.assistantId, apiUrl);
        const state = await clientRef.current.threads.getState(candidate);
        if (stopped) return;
        checkSavedState(saved, state);
        const messages = (state.values as { messages?: LangChainMessage[] })?.messages ?? [];
        lastCountRef.current = messages.length;
        eventsRef.current = savedEvents(messages);
        setEvents(eventsRef.current);
        activeQuestionRef.current = restoredQuestion(state);
        setActiveQuestion(activeQuestionRef.current);
        if (activeQuestionRef.current) { runStateRef.current = "paused"; setRunState("paused"); }
        threadIdRef.current = saved.threadId;
        workspaceRef.current = saved.workspacePath ?? runtimeWorkspace();
        assistantIdRef.current = saved.assistantId;
        threadAssistantRef.current = saved.assistantId;
        setAssistantId(saved.assistantId);
        setAssistantOverride(saved.assistantId);
        blueRestoreBlockedRef.current = false;
      } catch (error) {
        if (stopped) return;
        threadIdRef.current = null;
        setError(`${SESSION_RESTORE_ERROR_PREFIX}${error instanceof Error ? error.message : String(error)}`);
      } finally { if (!stopped) { restoringRef.current = false; setRestoring(false); } }
    };
    void restore();
    return () => { stopped = true; };
  }, []);

  const addEvent = useCallback(
    (partial: Omit<AgentEvent, "id" | "timestamp">) => {
      const newEvent: AgentEvent = {
        ...partial,
        id: `evt-${++_nextEventId}`,
        timestamp: Date.now(),
      };
      eventsRef.current.push(newEvent);
      setEvents([...eventsRef.current]);
    },
    [],
  );

  const addSystemEvent = useCallback(
    (content: string) => {
      addEvent({ type: "system", content });
    },
    [addEvent],
  );

  const resetStreamState = useCallback(() => {
    runStateRef.current = "idle";
    setRunState("idle");
    setPendingTool(null);
    setStreamingText("");
    setStreamStats(null);
    setActiveAgent(null);
  }, []);

  // ── Enqueue / clear queue ───────────────────────────────────────

  const enqueue = useCallback(
    (message: string) => {
      queuedMessageRef.current = [...queuedMessageRef.current, message];
      setQueuedMessages(queuedMessageRef.current);
      addEvent({ type: "system", content: `Queued: "${message}"` });
    },
    [addEvent],
  );

  const clearQueuedMessage = useCallback(() => {
    queueGenerationRef.current++;
    queuedMessageRef.current = [];
    setQueuedMessages([]);
  }, []);

  const removeQueuedMessage = useCallback((index: number) => {
    queuedMessageRef.current = queuedMessageRef.current.filter((_, position) => position !== index);
    setQueuedMessages(queuedMessageRef.current);
  }, []);
  const editQueuedMessage = useCallback((index: number, message: string) => {
    if (!message.trim()) return;
    queuedMessageRef.current = queuedMessageRef.current.map((value, position) => position === index ? message : value);
    setQueuedMessages(queuedMessageRef.current);
  }, []);

  // ── Stream event processing (shared by submit and resume) ──────

  const processStream = useCallback(
    async (
      stream: AsyncIterable<{ id?: unknown; event: string; data: unknown }>,
      abortController: AbortController,
    ) => {
      // Capture run_id from the first metadata event for interrupt/cancel
      // LangGraph SDK emits: { event: "metadata", data: { run_id, thread_id } }
      const toolCallArgs = new Map<string, Record<string, unknown>>();
      const toolCallNames = new Map<string, string>();
      const liveText = new LiveMessageText();
      let cumTotal = 0;
      let cumPrompt = 0;
      let cumCompletion = 0;
      let completionReceived = false;
      let serverErrorReceived = false;


      const handleCustomEvent = (data: SubagentCustomEvent) => {
        // Budget warning from BudgetMiddleware — outside SubagentEventType.
        const raw = data as unknown as Record<string, unknown>;
        const runtimeType = typeof raw.type === "string" ? raw.type : "";
        if (["runtime_status", "model_fallback_engaged", "compact.start", "compact.end", "summarization_skipped"].includes(runtimeType)) {
          setRuntimeStatus(current => runtimeEvent(current, runtimeType, raw));
          if (runtimeType === "summarization_skipped") addSystemEvent("Automatic compaction was skipped; context was not reduced on this turn.");
          return;
        }
        if (["budget_warning", "budget_usage", "budget_exceeded"].includes(runtimeType)) {
          const d = data as unknown as {spent_usd?: number; cap_usd?: number; used_pct?: number};
          if (![d.spent_usd, d.cap_usd, d.used_pct].every(value => typeof value === "number" && Number.isFinite(value))) return;
          if (runtimeType === "budget_exceeded") { serverErrorReceived = true; addSystemEvent("The configured budget cap was reached; model execution is blocked."); }
          setBudgetUsage({
            spent: d.spent_usd ?? 0,
            cap: d.cap_usd ?? 0,
            pct: d.used_pct ?? 0,
          });
          return;
        }
        if (runtimeType === "budget_spend_untracked") { serverErrorReceived = true; addSystemEvent("The selected route cannot verify spend for the configured cap; model execution is blocked."); return; }
        // Keep malformed tagged events visible, but never let them fall back
        // into an untagged legacy session. Do not coerce invocation identities.
        const sessionId = raw.session_id;
        const validIdentity = sessionId === undefined ||
          (typeof sessionId === "string" && sessionId.trim().length > 0);
        const delegatedIdentity = {
          subagent: validIdentity ? data.agent : undefined,
          sessionId: typeof sessionId === "string" && validIdentity ? sessionId : undefined,
        };
        switch (data.type) {
          case "subagent_start":
            setActiveAgent(data.agent);
            addEvent({
              type: "subagent_start",
              content: data.prompt ?? `Starting ${data.agent}`,
              ...delegatedIdentity,
            });
            break;

          case "subagent_tool_call":
            setPendingTool({
              name: data.tool ?? "",
              args: data.args ?? {},
            });
            break;

          case "subagent_tool_result": {
            setPendingTool(null);
            const status: "success" | "error" =
              data.status === "error" ? "error" : "success";

            if (data.tool === "bash") {
              addEvent({
                type: "bash_result",
                content: data.content ?? "",
                toolName: "bash",
                toolArgs: data.args ?? {},
                status,
                ...delegatedIdentity,
              });
            } else {
              addEvent({
                type: "tool_result",
                content: data.content ?? "",
                toolName: data.tool ?? "",
                toolArgs: data.args ?? {},
                status,
                ...delegatedIdentity,
              });
            }
            break;
          }

          case "subagent_message":
            addEvent({
              type: "ai_message",
              content: data.text ?? "",
              ...delegatedIdentity,
            });
            break;

          case "subagent_end":
            addEvent({
              type: "subagent_end",
              content: data.elapsed
                ? `Completed (${Math.floor(data.elapsed / 1000)}s)`
                : "Completed",
              ...delegatedIdentity,
              status: data.error ? "error" : "success",
            });
            setActiveAgent(threadAssistantRef.current);
            setPendingTool(null);
            break;

          case "background_complete": {
            // SandboxNotificationMiddleware fires this when a background
            // bash session finishes. The middleware also injects the
            // captured output into the agent's message stream as a
            // <system-reminder>, so the agent doesn't need to call
            // bash_output — this event exists purely so the CLI can
            // render a Claude-Code-style "● Background command ..."
            // line with the output inline, instead of leaving the
            // operator with just a tool-call shadow.
            const exit = data.exit_code;
            const status: "success" | "error" =
              exit === 0 || exit === null || exit === undefined ? "success" : "error";
            addEvent({
              type: "background_complete",
              content: data.content ?? "",
              session: data.session,
              command: data.command,
              exitCode: exit ?? null,
              elapsed: data.elapsed,
              status,
              ...delegatedIdentity,
            });
            break;
          }

          case "planning_draft_ready": {
            addEvent({
              type: "system",
              content:
                "Planning draft ready for review. Plan remains active; use /mode red after reviewing the documents.",
              ...delegatedIdentity,
            });
            break;
          }

          case "engagement_ready": {
            addEvent({
              type: "system",
              content:
                "Planning complete. Review the scope, then use /mode red to start Red explicitly.",
              ...delegatedIdentity,
            });
            break;
          }

          case "ask_user_question": {
            // The backend tool body re-runs once on Command(resume=...) so the
            // same custom event arrives twice. Dedupe by tool_call_id.
            const sourceId = data.id ?? "";
            if (sourceId && askedQuestionIds.current.has(sourceId)) {
              break;
            }
            if (sourceId) askedQuestionIds.current.add(sourceId);

            const question = data.question ?? "";
            const header = data.header ?? "";
            const options = (data.options ?? []) as AskUserOption[];
            const multiSelect = !!data.multi_select;
            const allowOther = !!data.allow_other;

            addEvent({
              type: "ask_user_question",
              content: question,
              ...delegatedIdentity,
              sourceId,
              question,
              header,
              options,
              multiSelect,
              allowOther,
            });
            setPendingTool(null);
            activeQuestionRef.current = {
              sourceId,
              question,
              header,
              options,
              multiSelect,
              allowOther,
            };
            setActiveQuestion(activeQuestionRef.current);
            // The backend interrupt() will pause the stream; flag the run as
            // paused immediately so the REPL hides the normal prompt and
            // shows the picker.
            runStateRef.current = "paused";
            setRunState("paused");
            break;
          }
        }
      };

      retryTargetRef.current = null;
      let ready = (): void => {};
      runIdRef.current = null;
      streamReadyRef.current = new Promise<void>((resolve) => { ready = resolve; });
      streamReadyResolveRef.current = ready;
      const recoveredStream = recoverStream(stream, {
        canReconnect: () => !abortController.signal.aborted && cancellingRef.current?.stream !== abortController && !completionReceived && !serverErrorReceived &&
          activeQuestionRef.current === null && threadIdRef.current !== null && runIdRef.current !== null,
        reconnect: lastEventId => clientRef.current.runs.joinStream(threadIdRef.current!, runIdRef.current!, {
          lastEventId, signal: abortController.signal, cancelOnDisconnect: false,
        }),
        onReconnect: () => {
          if (abortController.signal.aborted || cancellingRef.current?.stream === abortController) return;
          setRunState("connecting");
          addSystemEvent("Reconnecting to the existing run…");
        },
        onRecovered: () => {
          if (abortController.signal.aborted || cancellingRef.current?.stream === abortController) return;
          setRunState("streaming");
          addSystemEvent("Reconnected to the existing run.");
        },
      });
      for await (const event of recoveredStream) {
        if (abortController.signal.aborted) break;

        // Capture run_id from metadata event for precise interrupt/cancel
        if (event.event === "metadata") {
          const meta = event.data as { run_id?: string };
          if (meta.run_id) {
            runIdRef.current = meta.run_id;
            ready();
          }
          continue;
        }

        // Keep reading only until metadata arrives for a pending hard cancel.
        // Aborting earlier would lose the identity of server-side work.
        if (cancellingRef.current?.stream === abortController) continue;

        // Handle server-side errors (LLM connection failures, etc.)
        if (event.event === "error") {
          const errData = event.data as
            | { message?: string; error?: string }
            | string;
          const errMsg =
            typeof errData === "string"
              ? errData
              : errData?.message ?? errData?.error ?? "Server error";
          setError(errMsg);
          serverErrorReceived = true;
          continue;
        }

        // Handle custom events (sub-agent streaming from StreamingRunnable)
        if (event.event === "custom") {
          const data = event.data as SubagentCustomEvent;
          if (data && typeof data === "object" && "type" in data) {
            handleCustomEvent(data);
          }
          continue;
        }

        // Belt-and-braces: a LangGraph interrupt() bubbles up as an
        // `updates` chunk with `__interrupt__` even if the preceding custom
        // event was lost. Surface the picker from the interrupt payload so
        // the run never silently ends with the operator stranded.
        if (event.event === "updates") {
          const updates = event.data as
            | { __interrupt__?: Array<{ value?: unknown }> }
            | undefined;
          const interrupts = updates?.__interrupt__;
          if (Array.isArray(interrupts)) {
            for (const it of interrupts) {
              const v = it?.value;
              if (
                v &&
                typeof v === "object" &&
                "type" in v &&
                (v as { type: unknown }).type === "ask_user_question"
              ) {
                handleCustomEvent(v as SubagentCustomEvent);
              }
            }
          }
          continue;
        }

        // Server "messages" mode emits cumulative partial/complete snapshots;
        // messages-tuple emits one [chunk, metadata] delta. Child namespace
        // events stay with the existing subagent custom-event renderer.
        const live = liveText.update(event.event, event.data);
        if (live !== undefined) {
          setStreamingText(live);
          continue;
        }

        if (event.event !== "values") continue;

        const data = event.data as {
          messages?: LangChainMessage[];
        };
        const messages = data.messages ?? [];
        setStreamingText(liveText.finalize(messages));
        const newMessages = messages.slice(lastCountRef.current);
        lastCountRef.current = messages.length;

        for (const msg of newMessages) {
          if (msg.type === "human") continue;

          if (msg.type === "ai") {
            const servedModel = msg.response_metadata?.model_name ?? msg.response_metadata?.model;
            if (servedModel && /^[A-Za-z0-9][A-Za-z0-9._:/+@-]{0,255}$/.test(servedModel)) setRuntimeStatus(current => current ? { ...current, servedModel } : current);
            // Extract token usage
            const usage = msg.response_metadata?.token_usage;
            if (usage) {
              if (typeof usage.prompt_tokens === "number" && Number.isFinite(usage.prompt_tokens) && usage.prompt_tokens >= 0) setRuntimeStatus(current => current ? { ...current, contextTokens: usage.prompt_tokens!, estimated: false } : current);
              cumTotal += usage.total_tokens ?? 0;
              cumPrompt += usage.prompt_tokens ?? 0;
              cumCompletion += usage.completion_tokens ?? 0;
              setStreamStats((prev) =>
                prev
                  ? { ...prev, totalTokens: cumTotal, promptTokens: cumPrompt, completionTokens: cumCompletion }
                  : prev,
              );
            }

            // Emit AI text content (even when tool_calls are present)
            const text = stripResultTags(extractText(msg.content));
            if (text) {
              addEvent({ type: "ai_message", content: text });
            }

            const invalidToolCount = msg.invalid_tool_calls?.length ?? 0;
            if (invalidToolCount > 0) {
              const runReference = runIdRef.current ? ` Run: ${runIdRef.current}.` : "";
              addEvent({
                type: "system",
                content: `The model returned invalid tool calls. Inspect the model response format.${runReference}`,
              });
            }

            if (msg.tool_calls?.length) {
              for (const tc of msg.tool_calls) {
                toolCallArgs.set(tc.id, tc.args);
                toolCallNames.set(tc.id, tc.name);
                if (tc.name === "task") {
                  // Emit delegate event for sub-agent dispatch
                  addEvent({
                    type: "delegate",
                    content: (tc.args.description as string) ?? "",
                    subagent: (tc.args.subagent_type as string) ?? "",
                  });
                } else {
                  setPendingTool({ name: tc.name, args: tc.args });
                }
              }
            } else {
              setPendingTool(null);
              completionReceived = true;
              if (!text && invalidToolCount === 0) {
                const finishReason = msg.response_metadata?.finish_reason
                  ?? msg.response_metadata?.stop_reason;
                let diagnosis = "The model returned no displayable text or tool calls; the cause is unknown.";
                if (finishReason === "length" || finishReason === "max_tokens") {
                  diagnosis = "The provider reported an output token limit with no displayable text or tool calls.";
                } else if (finishReason === "content_filter") {
                  diagnosis = "The provider reported a content filter with no displayable text or tool calls.";
                }
                const runReference = runIdRef.current ? ` Run: ${runIdRef.current}.` : "";
                addEvent({
                  type: "system",
                  content: `${diagnosis}${runReference} Inspect the server and model logs for this run.`,
                });
              }
            }

          } else if (msg.type === "tool") {
            const content =
              typeof msg.content === "string"
                ? msg.content
                : extractText(msg.content);
            const tcId = msg.tool_call_id ?? "";
            const args = toolCallArgs.get(tcId) ?? {};
            const toolName = msg.name ?? toolCallNames.get(tcId) ?? "";
            const status: "success" | "error" =
              msg.status === "error" ? "error" : "success";

            setPendingTool(null);

            // Suppress task() tool results — already shown via sub-agent custom events
            if (toolName === "task") continue;

            if (toolName === "bash") {
              addEvent({
                type: "bash_result",
                content,
                toolName: "bash",
                toolArgs: args,
                status,
              });
            } else {
              addEvent({
                type: "tool_result",
                content,
                toolName,
                toolArgs: args,
                status,
              });
            }
          }
        }
      }

      if (abortController.signal.aborted || cancellingRef.current?.stream === abortController) return;

      // Detect unexpected disconnection: stream ended but no completion event.
      //
      // ``ask_user_question`` ends the stream by raising LangGraph's
      // ``interrupt()`` \u2014 the run is PAUSED, not lost. ``activeQuestionRef``
      // is the same signal ``handleStreamComplete`` already uses to keep
      // runState=paused and render the picker. Without this guard every
      // interview turn surfaced a bogus "Connection to server lost" notice
      // even though the run was sitting in a clean interrupt waiting for the
      // operator's pick.
      const interrupted = activeQuestionRef.current !== null;
      if (!completionReceived && !serverErrorReceived && !abortController.signal.aborted && !interrupted && !interruptRef.current && !switchingRef.current) {
        addSystemEvent(
          "\u26a0\ufe0f Connection to server lost. The run continues server-side. "
          + "Use /resume and select this saved session to reconnect.",
        );
        setRunState("idle");
      }
      return completionReceived && !serverErrorReceived;
    },
    [addEvent, addSystemEvent, setRunState],
  );

  // ── Handle stream completion (shared by submit and resume) ─────

  const handleStreamComplete = useCallback(
    (abortController: AbortController, drainQueue = true) => {
      if (abortController.signal.aborted) return;
      streamReadyResolveRef.current?.();
      streamReadyResolveRef.current = null;
      if (cancellingRef.current?.stream === abortController) return;
      setStreamingText("");
      // The server can end SSE before acknowledging its pause. Keep the run
      // identity and active keyboard state until that control request settles.
      if (interruptRef.current || switchingRef.current) {
        deferredCompletionRef.current = abortController;
        return;
      }

      // The stream ended because the backend tool called langgraph.interrupt
      // and is waiting for the operator's pick. Keep runState=paused so the
      // REPL renders the picker, but null abortRef so a follow-up submit/
      // cancel is not silently blocked by a completed AbortController.
      if (activeQuestionRef.current) {
        abortRef.current = null;
        return;
      }

      abortRef.current = null;
      runIdRef.current = null;
      resetStreamState();

      // Auto-submit queued message
      const pending = queuedMessageRef.current[0];
      if (pending && drainQueue && !switchingRef.current && !interruptRef.current && !cancellingRef.current) {
        queuedMessageRef.current = queuedMessageRef.current.slice(1);
        setQueuedMessages(queuedMessageRef.current);
        const assistant = assistantIdRef.current;
        const generation = queueGenerationRef.current;
        setTimeout(() => {
          if (queueGenerationRef.current !== generation) return;
          if (assistantIdRef.current === assistant && !switchingRef.current && !interruptRef.current && !cancellingRef.current) submitRef.current(pending);
          else {
            const saved = modeSessionsRef.current.get(assistant);
            if (saved) saved.queued = [pending, ...saved.queued];
            else { queuedMessageRef.current = [pending, ...queuedMessageRef.current]; setQueuedMessages(queuedMessageRef.current); }
          }
        }, 0);
      }
    },
    [resetStreamState],
  );

  const flushDeferredCompletion = useCallback(() => {
    const stream = deferredCompletionRef.current;
    deferredCompletionRef.current = null;
    if (stream) handleStreamComplete(stream, false);
  }, [handleStreamComplete]);

  const pauseRun = useCallback(async (signal?: AbortSignal): Promise<RunState> => {
    const deadline = performance.now() + 10_000;
    const stream = abortRef.current;
    const ready = streamReadyRef.current;
    if (stream && ready) {
      await runControlRequest(() => ready, deadline, "Timed out waiting for the run ID; retry pausing or switching mode.", signal);
    }
    signal?.throwIfAborted();
    const threadId = threadIdRef.current;
    const runId = runIdRef.current;
    const active = abortRef.current !== null;
    if (active && ready) {
      if (!threadId || !runId) throw new Error("No run ID was received; server pause could not be confirmed.");
      await runControlRequest(
        requestSignal => clientRef.current.runs.cancel(threadId, runId, true, "interrupt", { signal: requestSignal }),
        deadline,
        "Server pause did not acknowledge within 10 seconds.",
        signal,
      );
    }
    signal?.throwIfAborted();
    stream?.abort();
    abortRef.current = null;
    streamReadyRef.current = null;
    return active && (runId || runStateRef.current === "paused") ? "paused" : active ? "idle" : runStateRef.current;
  }, []);

  // ── Interrupt (pause at checkpoint) ────────────────────────────

  const interrupt = useCallback(async (): Promise<void> => {
    if (switchingRef.current || interruptRef.current || cancellingRef.current) return;
    const operation = new AbortController();
    interruptRef.current = operation;
    try {
      const pausedState = await pauseRun(operation.signal);
      operation.signal.throwIfAborted();
      resetStreamState();
      runStateRef.current = pausedState;
      setRunState(pausedState);
      addSystemEvent(pausedState === "paused"
        ? "Paused. Type /resume to continue, or send a new message."
        : "No active run to pause.");
    } catch (error) {
      if (operation.signal.aborted) return;
      const message = `Could not pause: ${error instanceof Error ? error.message : String(error)}`;
      setError(message);
      addSystemEvent(message);
    } finally {
      if (interruptRef.current === operation) interruptRef.current = null;
      flushDeferredCompletion();
    }
  }, [addSystemEvent, pauseRun, resetStreamState, flushDeferredCompletion]);

  // ── Cancel (hard abort, no resume) ─────────────────────────────

  const hardCancel = useCallback((retryRunId?: string) => {
    // A hard cancel may supersede an operator pause, never a mode switch.
    if (switchingRef.current || cancellingRef.current) return;
    const stream = abortRef.current;
    const ready = stream ? streamReadyRef.current : null;
    const threadId = threadIdRef.current;
    const knownRunId = retryRunId ?? runIdRef.current;
    const operation = { stream };
    cancellingRef.current = operation;
    interruptRef.current?.abort();
    queueGenerationRef.current++;
    queuedMessageRef.current = [];
    setQueuedMessages([]);
    activeQuestionRef.current = null;
    setActiveQuestion(null);
    resetStreamState();
    setError(null);

    // Before dispatch, stopping the local preparation is sufficient. After
    // dispatch, retain the stream just long enough to identify the SAME run.
    if (knownRunId || !ready) stream?.abort();
    if (!knownRunId && !ready) {
      abortRef.current = null;
      cancellingRef.current = null;
      addSystemEvent("Stopped before a run was dispatched.");
      return;
    }
    addSystemEvent("Cancelling run…");
    const cancelRun = async () => {
      const deadline = performance.now() + 10_000;
      try {
        if (!knownRunId && ready) {
          await runControlRequest(() => ready, deadline, "Timed out waiting for the run ID.");
        }
        const runId = knownRunId ?? runIdRef.current;
        stream?.abort();
        if (!threadId || !runId) throw new Error("No run ID was received.");
        retryTargetRef.current = { threadId, runId };
        await runControlRequest(
          signal => clientRef.current.runs.cancel(threadId, runId, true, "rollback", { signal }),
          deadline,
          "Server cancellation did not acknowledge within 10 seconds.",
        );
        retryTargetRef.current = null;
        // A rollback acknowledgement does not establish that background activity stopped.
        addSystemEvent("Cancellation request acknowledged. Background activity may still be running.");
      } catch (error) {
        stream?.abort();
        const hint = retryTargetRef.current
          ? " Press Ctrl+C to retry before starting another run, or Ctrl+D twice to exit."
          : "";
        const message = `Local stream stopped, but server cancellation could not be confirmed: ${error instanceof Error ? error.message : String(error)} The run may still be active.${hint}`;
        setError(message);
        addSystemEvent(message);
      } finally {
        abortRef.current = null;
        runIdRef.current = null;
        streamReadyRef.current = null;
        streamReadyResolveRef.current = null;
        deferredCompletionRef.current = null;
        if (cancellingRef.current === operation) cancellingRef.current = null;
      }
    };
    void cancelRun();
  }, [addSystemEvent, resetStreamState]);

  const cancel = useCallback(() => hardCancel(), [hardCancel]);
  const retryCancel = useCallback(() => {
    // Ctrl+C during the acknowledgement window must not exit or send twice.
    if (cancellingRef.current) return true;
    const target = retryTargetRef.current;
    if (!target || target.threadId !== threadIdRef.current) return false;
    if (switchingRef.current || restoringRef.current || abortRef.current || interruptRef.current ||
        runStateRef.current !== "idle") return true;
    hardCancel(target.runId);
    return true;
  }, [hardCancel]);

  // ── Clear ──────────────────────────────────────────────────────

  /** Dismiss the current error banner (esc). Next submit also clears it. */
  const clearError = useCallback(() => {
    setError(null);
  }, []);

  const clearBlueRestoreBlock = useCallback(() => {
    if (!blueRestoreBlockedRef.current) return;
    blueRestoreBlockedRef.current = false;
    setError((current) => current?.startsWith(SESSION_RESTORE_ERROR_PREFIX) ? null : current);
  }, []);

  const clearEvents = useCallback(() => {
    if (switchingRef.current || interruptRef.current || cancellingRef.current || restoringRef.current) return;
    if (abortRef.current || runStateRef.current !== "idle" || activeQuestionRef.current || queuedMessageRef.current.length > 0) {
      addSystemEvent("Finish or cancel the current run and handle /queue before starting a fresh conversation.");
      return;
    }
    retryTargetRef.current = null;
    eventsRef.current = [];
    setEvents([]);
    threadIdRef.current = null;
    blueRestoreBlockedRef.current = false;
    workspaceRef.current = runtimeWorkspace();
    lastCountRef.current = 0;
    runIdRef.current = null;
    queuedMessageRef.current = [];
    setQueuedMessages([]);
    setActiveQuestion(null);
    askedQuestionIds.current.clear();
    setRunState("idle");
  }, [addSystemEvent]);

  const selectAssistant = useCallback(async (next: string, commit?: () => Promise<void>): Promise<boolean> => {
    if (restoringRef.current) {
      addSystemEvent("Wait for session restoration before switching mode.");
      return false;
    }
    if (switchingRef.current || interruptRef.current || cancellingRef.current) {
      addSystemEvent("A mode switch or run control operation is already in progress. Retry after it finishes.");
      return false;
    }
    const current = assistantIdRef.current;
    if (next === current && !commit && next !== "decepticon_intake") {
      clearBlueRestoreBlock();
      return true;
    }
    switchingRef.current = true;
    try {
      if (next === "decepticon_intake") await assertIntakeGraphRegistered(apiUrl);
      if (next === current && !commit) {
        clearBlueRestoreBlock();
        return true;
      }
      // Fail closed before committing a Blue switch the server cannot
      // serve: the Rust Quantum server registers a closed graph set, so
      // `autobot` may be absent even with a running sensor (#1301).
      if (next === "autobot" && next !== current && !(await assistantGraphRegistered(next, apiUrl))) {
        throw new DOMException("Blue graph (autobot) is not registered on this server. Install the optional AutoBot package or connect to a server with Blue support.", "NotAllowedError");
      }
      const pausedState = await pauseRun();
      resetStreamState();
      runStateRef.current = pausedState;
      setRunState(pausedState);
      if (commit) await commit();
      if (next === current) return true;
      modeSessionsRef.current.set(current, {
        threadId: threadIdRef.current,
        workspacePath: workspaceRef.current,
        events: [...eventsRef.current],
        lastCount: lastCountRef.current,
        runState: pausedState,
        runId: runIdRef.current,
        question: activeQuestionRef.current,
        askedIds: new Set(askedQuestionIds.current),
        queued: queuedMessageRef.current,
      });
      const saved = modeSessionsRef.current.get(next);
      const previous = !saved && resumeThread ? (await listThreads({ assistantId: next, limit: 1 }))[0] : undefined;
      let previousEvents: AgentEvent[] = [];
      let previousCount = 0;
      let previousQuestion: ActiveQuestion | null = null;
      if (previous) {
        const validated = await validateThread(previous.threadId);
        if (validated.assistantId !== next) {
          throw new Error("Session assistant changed. Refresh the session list.");
        }
        const state = await clientRef.current.threads.getState(previous.threadId);
        checkSavedState(validated, state);
        const messages = (state.values as { messages?: LangChainMessage[] })?.messages ?? [];
        previousCount = messages.length;
        previousQuestion = restoredQuestion(state);
        previousEvents = savedEvents(messages);
      }
      retryTargetRef.current = null;
      threadIdRef.current = saved?.threadId ?? previous?.threadId ?? null;
      workspaceRef.current = saved?.workspacePath ?? previous?.workspacePath ?? runtimeWorkspace();
      lastCountRef.current = saved?.lastCount ?? previousCount;
      eventsRef.current = [...(saved?.events ?? previousEvents)];
      setEvents(eventsRef.current);
      runIdRef.current = saved?.runId ?? null;
      activeQuestionRef.current = saved?.question ?? previousQuestion;
      setActiveQuestion(activeQuestionRef.current);
      askedQuestionIds.current = new Set(saved?.askedIds);
      queuedMessageRef.current = saved?.queued ?? [];
      setQueuedMessages(queuedMessageRef.current);
      resetStreamState();
      runStateRef.current = saved?.runState ?? (previousQuestion ? "paused" : "idle");
      setRunState(runStateRef.current);
      setError(null);
      assistantIdRef.current = next;
      threadAssistantRef.current = next;
      setAssistantId(next);
      blueRestoreBlockedRef.current = false;
      return true;
    } catch (error) {
      const message = `Could not switch mode: ${error instanceof Error ? error.message : String(error)}`;
      setError(message);
      addSystemEvent(message);
      return false;
    } finally {
      switchingRef.current = false;
      flushDeferredCompletion();
    }
  }, [addSystemEvent, clearBlueRestoreBlock, resetStreamState, pauseRun, flushDeferredCompletion]);

  // ── Submit (only when idle or paused) ──────────────────────────

  const submit = useCallback(
    (message: string): void => {
      if (restoringRef.current) { addSystemEvent("Session restoration is in progress; retry shortly."); return; }
      if (blueRestoreBlockedRef.current) {
        addSystemEvent("Blue session restore is blocked. Use /resume to retry or /new to start a fresh conversation.");
        return;
      }
      // If streaming/connecting, callers should use enqueue() instead
      if (switchingRef.current || interruptRef.current || cancellingRef.current) {
        addSystemEvent("Mode switch or run control operation in progress. Send this message again after it finishes.");
        return;
      }
      if (abortRef.current) return;

      const selectedAssistant = getAssistantOverride() || assistantIdRef.current;
      if (threadIdRef.current && selectedAssistant !== threadAssistantRef.current) {
        threadIdRef.current = null;
        lastCountRef.current = 0;
        askedQuestionIds.current.clear();
      }
      threadAssistantRef.current = selectedAssistant;
      setAssistantId(selectedAssistant);

      // If paused, cancel the paused run gracefully. Use "interrupt"
      // strategy to preserve thread state so the follow-up message
      // can see prior tool results and context (#617).
      if (runStateRef.current === "paused") {
        const threadId = threadIdRef.current;
        const runId = runIdRef.current;
        if (threadId && runId) {
          clientRef.current.runs
            .cancel(threadId, runId, false, "interrupt")
            .catch(() => {});
        }
        runIdRef.current = null;
        // Clear any leftover picker so a fresh submit does not render on top
        // of a stale ask_user_question.
        setActiveQuestion(null);
      }

      setRunState("connecting");
      addEvent({ type: "user", content: message });

      const abortController = new AbortController();
      abortRef.current = abortController;

      streamReadyRef.current = null;
      const runStream = async () => {
        const client = clientRef.current;
        setError(null);

        let purpose: RolePurpose;
        let configurable: Record<string, unknown> | undefined;
        try {
          purpose = await assertAssistantReady(selectedAssistant, apiUrl);
          configurable = buildConfigurable(purpose, workspaceRef.current);
        } catch (error) {
          if (abortController.signal.aborted) return;
          const denied = error instanceof Error ? error.message : "Mode prerequisite failed.";
          setError(denied);
          addEvent({ type: "system", content: denied });
          handleStreamComplete(abortController, false);
          return;
        }

        // Create thread if needed (retry for server startup race condition)
        if (!threadIdRef.current) {
          const maxRetries = 5;
          for (let attempt = 1; attempt <= maxRetries; attempt++) {
            if (abortController.signal.aborted) return;
            try {
              const thread = await client.threads.create({
                metadata: threadMetadata(selectedAssistant, message, workspaceRef.current),
              });
              if (abortController.signal.aborted) return;
              threadIdRef.current = thread.thread_id;
              break;
            } catch (err) {
              if (abortController.signal.aborted) return;
              if (attempt === maxRetries) {
                const msg =
                  err instanceof Error ? err.message : "Failed to create thread";
                const connectionError = `Connection failed: ${msg}`;
                setError(connectionError);
                addEvent({ type: "system", content: connectionError });
                handleStreamComplete(abortController, false);
                return;
              }
              // Server may still be loading graphs — wait and retry
              await new Promise((r) => setTimeout(r, 2000));
            }
          }
        }

        if (abortController.signal.aborted) return;

        setRunState("streaming");
        setPendingTool(null);
        setBudgetUsage(null);
        setRuntimeStatus(null);
        setActiveAgent(selectedAssistant);
        setStreamStats({ startTime: Date.now(), totalTokens: 0, promptTokens: 0, completionTokens: 0 });

        const input: Record<string, unknown> = {
          messages: [{ role: "user", content: message }],
        };
        if (purpose !== "intake") {
          input.model_override = getModelOverride();
          Object.assign(input, runControlInput());
        }

        const streamConfig = configurable ? { configurable } : undefined;

        let completed = false;
        try {
          const stream = client.runs.stream(
            threadIdRef.current!,
            selectedAssistant,
            {
              input,
              ...(streamConfig ? { config: streamConfig } : {}),
              ...STREAM_OPTIONS,
              onDisconnect: "continue",
              signal: abortController.signal,
            },
          );

          completed = (await processStream(stream, abortController)) === true;
        } catch (err) {
          // Ignore abort errors — triggered by interrupt() or cancel()
          if (abortController.signal.aborted) return;
          if (cancellingRef.current?.stream !== abortController) {
            const msg =
              err instanceof Error ? err.message : "Unknown streaming error";
            setError(msg);
          }
        }

        handleStreamComplete(abortController, completed);
      };

      runStream().catch((err) => {
        if (abortController.signal.aborted) return;
        setError(err instanceof Error ? err.message : "Unknown error");
        abortRef.current = null;
        runIdRef.current = null;
        resetStreamState();
      });
    },
    [addEvent, processStream, handleStreamComplete, resetStreamState, apiUrl, restoring],
  );

  // Ref to submit for use in deferred auto-submit (avoids stale closure)
  const submitRef = useRef(submit);
  submitRef.current = submit;

  const prepareResume = useCallback(async (controller: AbortController): Promise<{ readonly purpose: RolePurpose; readonly configurable: Record<string, unknown> | undefined } | null> => {
    try {
      const purpose = await assertAssistantReady(threadAssistantRef.current, apiUrl);
      const configurable = buildConfigurable(purpose, workspaceRef.current);
      return controller.signal.aborted ? null : { purpose, configurable };
    } catch (error) {
      if (controller.signal.aborted) return null;
      const denied = error instanceof Error ? error.message : "Mode prerequisite failed.";
      setError(denied);
      addSystemEvent(denied);
      abortRef.current = null;
      return null;
    }
  }, [addSystemEvent, apiUrl]);

  // ── Answer a structured ask_user_question prompt ───────────────

  const answerQuestion = useCallback(
    (value: string | string[]): void => {
      if (switchingRef.current || interruptRef.current || cancellingRef.current || abortRef.current) return;
      streamReadyRef.current = null;
      const current = activeQuestionRef.current;
      if (!current) return;

      if (!threadIdRef.current) {
        addEvent({ type: "system", content: "No active thread — cannot resume." });
        setRunState("idle");
        return;
      }

      const abortController = new AbortController();
      abortRef.current = abortController;

      const runResume = async () => {
        const client = clientRef.current;
        setError(null);
        const prepared = await prepareResume(abortController);
        if (!prepared) return;

        try {
          const state = await client.threads.getState(threadIdRef.current!);
          const msgs = (state.values as { messages?: unknown[] })?.messages;
          if (!abortController.signal.aborted && msgs) lastCountRef.current = msgs.length;
        } catch { /* proceed with current count */ }

        if (abortController.signal.aborted) return;

        const display = Array.isArray(value) ? value.join(", ") : value;
        addEvent({
          type: "ask_user_answer",
          content: display,
          subagent: threadAssistantRef.current,
          sourceId: current.sourceId,
        });
        if (current.sourceId) askedQuestionIds.current.add(current.sourceId);
        activeQuestionRef.current = null;
        setActiveQuestion(null);

        setRunState("streaming");
        setPendingTool(null);
        setStreamStats({
          startTime: Date.now(),
          totalTokens: 0,
          promptTokens: 0,
          completionTokens: 0,
        });

        let completed = false;
        try {
          const configurable = prepared.configurable;
          const stream = client.runs.stream(
            threadIdRef.current!,
            threadAssistantRef.current,
            {
              command: {
                resume: value,
                ...(prepared.purpose === "intake"
                  ? {}
                  : { update: { model_override: getModelOverride(), ...runControlInput() } }),
              },
              ...(configurable ? { config: { configurable } } : {}),
              ...STREAM_OPTIONS,
              onDisconnect: "continue",
              signal: abortController.signal,
            },
          );
          completed = (await processStream(stream, abortController)) === true;
        } catch (err) {
          if (abortController.signal.aborted) return;
          if (cancellingRef.current?.stream !== abortController) setError(err instanceof Error ? err.message : "Answer submit failed");
        }
        handleStreamComplete(abortController, completed);
      };

      runResume().catch((err) => {
        if (abortController.signal.aborted) return;
        setError(err instanceof Error ? err.message : "Answer submit error");
        abortRef.current = null;
        runIdRef.current = null;
        resetStreamState();
      });
    },
    [addEvent, processStream, handleStreamComplete, resetStreamState, prepareResume],
  );

  // ── Resume (pause point OR previous session) ───────────────────

  const resume = useCallback(
    (value?: string, restoreSession = false): void => {
      if (switchingRef.current || interruptRef.current || cancellingRef.current || abortRef.current || restoringRef.current) return;
      streamReadyRef.current = null;
      const isPaused = runStateRef.current === "paused";
      const hasThread = !!threadIdRef.current;

      // Case 1: Paused — resume from checkpoint with Command({ resume })
      if (isPaused && hasThread && !restoreSession) {
        const abortController = new AbortController();
        abortRef.current = abortController;

        const runResume = async () => {
          const client = clientRef.current;
          setError(null);
          const prepared = await prepareResume(abortController);
          if (!prepared) return;
          if (value) addEvent({ type: "user", content: value });
          addEvent({ type: "system", content: "Resuming from checkpoint..." });

          try {
            const state = await client.threads.getState(threadIdRef.current!);
            const msgs = (state.values as { messages?: unknown[] })?.messages;
            if (!abortController.signal.aborted && msgs) lastCountRef.current = msgs.length;
          } catch { /* proceed with current count */ }

          if (abortController.signal.aborted) return;

          setRunState("streaming");
          setPendingTool(null);
          setActiveAgent(threadAssistantRef.current);
          setStreamStats({ startTime: Date.now(), totalTokens: 0, promptTokens: 0, completionTokens: 0 });

          let completed = false;
          try {
            const configurable = prepared.configurable;
            const stream = client.runs.stream(
              threadIdRef.current!,
              threadAssistantRef.current,
              {
                command: {
                  resume: value ?? true,
                  ...(prepared.purpose === "intake"
                    ? {}
                    : { update: { model_override: getModelOverride(), ...runControlInput() } }),
                },
                ...(configurable ? { config: { configurable } } : {}),
                ...STREAM_OPTIONS,
                onDisconnect: "continue",
                signal: abortController.signal,
              },
            );
            completed = (await processStream(stream, abortController)) === true;
          } catch (err) {
            if (abortController.signal.aborted) return;
            if (cancellingRef.current?.stream !== abortController) setError(err instanceof Error ? err.message : "Resume failed");
          }
          handleStreamComplete(abortController, completed);
        };

        runResume().catch((err) => {
          if (abortController.signal.aborted) return;
          setError(err instanceof Error ? err.message : "Resume error");
          abortRef.current = null;
          runIdRef.current = null;
          resetStreamState();
        });
        return;
      }

      // Case 2: Load a specific thread by ID (from session picker or --resume)
      if (value && (runStateRef.current === "idle" || (restoreSession && runStateRef.current === "paused"))) {
        if (queuedMessageRef.current.length > 0) {
          addSystemEvent("Handle waiting messages with /queue before switching sessions.");
          return;
        }
        restoringRef.current = true;
        setRestoring(true);
        const client = clientRef.current;
        void validateThread(value).then(async (saved) => {
          if (!hasThread && saved.assistantId === "autobot") blueRestoreBlockedRef.current = true;
          await assertSavedAssistantAvailable(saved.assistantId, apiUrl);
          const state = await client.threads.getState(value);
          checkSavedState(saved, state);
          const msgs = (state.values as { messages?: LangChainMessage[] })?.messages ?? [];
          const restored = savedEvents(msgs);
          const question = restoredQuestion(state);
          eventsRef.current = restored;
          setEvents([...restored]);
          lastCountRef.current = msgs.length;
          runIdRef.current = null;
          setRuntimeStatus(null);
          setBudgetUsage(null);
          activeQuestionRef.current = question;
          setActiveQuestion(activeQuestionRef.current);
          setRunState(activeQuestionRef.current ? "paused" : "idle");
          threadIdRef.current = value;
          workspaceRef.current = saved.workspacePath ?? runtimeWorkspace();
          assistantIdRef.current = saved.assistantId;
          threadAssistantRef.current = saved.assistantId;
          setAssistantId(saved.assistantId);
          setAssistantOverride(saved.assistantId);
          clearBlueRestoreBlock();
          await touchThread(value).catch((error: unknown) => addSystemEvent(`Session timestamp could not be saved: ${error instanceof Error ? error.message : String(error)}`));
          addEvent({ type: "system", content: "Session restored. Send a message to continue." });
        }).catch((error: unknown) => {
          addEvent({ type: "system", content: `Could not restore this session: ${error instanceof Error ? error.message : String(error)}` });
        }).finally(() => {
          restoringRef.current = false;
          setRestoring(false);
        });
        return;
      }

      // Case 3: Nothing to resume
      addEvent({ type: "system", content: "Nothing to resume." });
    },
    [addEvent, processStream, handleStreamComplete, resetStreamState, prepareResume, apiUrl, clearBlueRestoreBlock],
  );

  return {
    isRestoring: restoring,
    submit,
    interrupt,
    cancel,
    retryCancel,
    resume,
    enqueue,
    clearQueuedMessage,
    events,
    runState,
    isStreaming,
    pendingTool,
    streamingText,
    budgetUsage,
    runtimeStatus,
    streamStats,
    activeAgent,
    assistantId,
    queuedMessage: queuedMessages[0] ?? null,
    queuedMessages,
    removeQueuedMessage,
    editQueuedMessage,
    threadId: threadIdRef.current,
    activeQuestion,
    answerQuestion,
    error,
    clearError,
    clearEvents,
    addSystemEvent,
    selectAssistant,
    mutateWorkspace: (commit) => selectAssistant(assistantIdRef.current, commit),
  };
}
