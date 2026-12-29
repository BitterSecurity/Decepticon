import { useCallback, useEffect, useRef, useState } from "react";
import { z } from "zod";
import { readBlueCursor, writeBlueCursor } from "../utils/blueCursor.js";
import { blueDisplayText } from "../utils/blueText.js";

const PAGE_LIMIT = 100;
const RETAINED_LIMIT = 500;
const INLINE_LIMIT = 5;
const displayField = (max: number) => z.string().transform((value) => blueDisplayText(value, max)).optional();
const sequenceList = (values: readonly number[] | undefined) =>
  values?.length ? `${values.slice(0, 8).join(", ")}${values.length > 8 ? ", …" : ""}` : "?";
const formatCounters = (counters: Record<string, number> | undefined) =>
  Object.entries(counters ?? {}).slice(0, 8).map(([name, count]) => `${blueDisplayText(name, 64)}=${count}`).join(", ");

const notificationSchema = z.object({
  seq: z.number().int().nonnegative(),
  kind: z.enum(["detected", "assessment", "analysis_error", "watch_alert", "watch_error", "coverage_gap", "coverage_restored"]),
  payload: z.object({
    id: z.string(), rule_id: displayField(80), severity: displayField(24),
    analysis: displayField(600), start_seq: z.number().optional(), end_seq: z.number().optional(),
    error: displayField(220), reason: displayField(80), revision: z.union([z.string(), z.number()]).optional(),
    counters: z.record(z.string(), z.number()).transform((values) => Object.fromEntries(Object.entries(values).slice(0, 8).map(([key, value]) => [blueDisplayText(key, 64), value]))).optional(),
    evidence: z.object({
      method: displayField(16), uri: z.string().transform((value) => blueDisplayText(value.split(/[?#]/, 1)[0], 160)).optional(),
      status: z.number().optional(), message_excerpt: displayField(180),
      event_seqs: z.array(z.number()).transform((values) => values.slice(0, 9)).optional(),
    }).optional(),
  }),
});
const pageSchema = z.object({
  notifications: z.array(notificationSchema).max(PAGE_LIMIT), next_after: z.number().int().nonnegative().optional(),
  latest_seq: z.number().int().nonnegative().optional(), has_more: z.boolean(),
});
export type BlueNotification = z.infer<typeof notificationSchema>;
export interface BlueState {
  readonly status: "unknown" | "connected" | "disconnected" | "unavailable";
  readonly notifications: readonly BlueNotification[];
  readonly unreadCount: number;
  readonly lastSequence: number;
  readonly collectorStatus: "unknown" | "healthy" | "gap";
  readonly aiStatus: "unknown" | "healthy" | "error";
  readonly error: string | null;
}
export interface BlueReviewState extends BlueState {
  readonly acknowledge: () => void;
}
// Blue runs continuous observation, so the agent's autonomous assessment should
// surface in the feed when it lands — not only when the operator asks. Inline a
// bounded slice of the agent's reasoning; /alerts shows the retained timeline.
function inlineAnalysis(analysis: string | undefined): string {
  const text = blueDisplayText(analysis, 400);
  return analysis && analysis.length > 400 ? `${text} (/alerts)` : text;
}

export function formatBlueNotification(notification: BlueNotification, language = process.env.DECEPTICON_LANGUAGE || "en"): string {
  const { payload } = notification;
  const id = blueDisplayText(payload.id, 128);
  if (language.toLowerCase().startsWith("ko")) {
    switch (notification.kind) {
      case "coverage_gap": {
        const reason = {
          collector_restarted: "수집기가 재시작되었습니다. 수집 카운터와 최근 이벤트의 연속성을 확인하세요.",
          receiver_state_replaced: "수신 저장소가 교체되거나 초기화되었습니다. 이전 관측 기록의 연속성을 확인하세요.",
          collector_data_loss: "수집 과정에서 기록이 유실되었습니다. /blue metrics에서 확인하세요. 이 구간에 공격이 없었다고 판단할 수 없습니다.",
        }[payload.reason ?? ""] ?? "수집기 또는 수신기가 응답하지 않습니다. /blue status에서 확인하세요.";
        return `[Blue Cell] 관측 공백: ${reason}`;
      }
      case "coverage_restored": return "[Blue Cell] 수집기가 다시 응답합니다. 이전 관측 공백은 여전히 확인이 필요합니다.";
      case "watch_alert": return `[Blue Cell] ${(payload.severity ?? "unknown").toUpperCase()} 상시 감시 경보. 근거 이벤트 ${sequenceList(payload.evidence?.event_seqs)}, 사건 ${id}.`;
      case "watch_error": return `[Blue Cell] 이벤트 ${payload.start_seq ?? "?"}–${payload.end_seq ?? "?"} AI 감시 실패. ${payload.error ?? "감시 상태를 확인하세요."}`;
      case "assessment": return `[Blue Cell 조사] 사건 ${id}: 평가가 준비되었습니다. /alerts에서 확인하세요.`;
      case "analysis_error": return `[Blue Cell] 사건 ${id}의 자동 조사가 완료되지 않았습니다. /blue analyze로 다시 시도하세요.`;
      default: return `[Blue Cell] ${(payload.severity ?? "unknown").toUpperCase()} ${payload.rule_id ?? "탐지"} 감지. ` +
        `${payload.evidence?.message_excerpt?.slice(0, 100) ?? [payload.evidence?.method, payload.evidence?.uri].filter(Boolean).join(" ")} ` +
        `사건 ${id}. 실제 영향은 조사 중입니다.`;
    }
  }
  // Blue's assessment text is the autonomous agent's reasoning, which the
  // monitor is instructed to produce in English, so the feed surfaces it
  // inline instead of only pointing at /alerts.
  const analysis = inlineAnalysis(payload.analysis);
  if (notification.kind === "coverage_gap") {
    if (payload.reason === "collector_restarted") {
      return "[Blue Cell] Collector restarted. Review the persisted collection counters and recent target events for observation continuity.";
    }
    if (payload.reason === "receiver_state_replaced") {
      return "[Blue Cell] Receiver store was replaced or reset. Verify the continuity of prior observations.";
    }
    if (payload.reason === "collector_data_loss") {
      const counters = formatCounters(payload.counters);
      return `[Blue Cell] Coverage gap: the collection pipeline dropped records. ${counters || "See /blue metrics for details."} The absence of attacks in this window cannot be established.`;
    }
    return "[Blue Cell] Coverage gap: the target log collector or receiver is not responding. Check /blue status.";
  }
  if (notification.kind === "coverage_restored") {
    return "[Blue Cell] Collector responded again. Previous coverage gaps cannot be assumed absent.";
  }
  if (notification.kind === "watch_alert") {
    const sequences = sequenceList(payload.evidence?.event_seqs);
    return `[Blue Cell] ${(payload.severity ?? "unknown").toUpperCase()} standing-watch alert. ` +
      `Evidence events ${sequences}, incident ${id}.` +
      (analysis ? `\n  Assessment: ${analysis}` : "");
  }
  if (notification.kind === "watch_error") {
    return `[Blue Cell] events ${payload.start_seq ?? "?"}–${payload.end_seq ?? "?"} –` +
      `AI watch failed. ${payload.error ?? "Check the watch state."}`;
  }
  if (notification.kind === "assessment") {
    return analysis
      ? `[Blue Cell investigation] incident ${id}: ${analysis}`
      : `[Blue Cell investigation] incident ${id}: assessment ready. /alerts for details.`;
  }
  if (notification.kind === "analysis_error") {
    return `[Blue Cell] incident ${id} automatic investigation did not complete. Retry with /blue analyze.`;
  }
  const evidence = payload.evidence ?? {};
  if (evidence.message_excerpt) {
    return `[Blue Cell] ${(payload.severity ?? "unknown").toUpperCase()} ${payload.rule_id ?? "detection"} detection. ` +
      `Target log: ${evidence.message_excerpt.slice(0, 100)} incident ${id}. Real impact under investigation.`;
  }
  const request = [evidence.method, evidence.uri].filter(Boolean).join(" ");
  return `[Blue Cell] ${(payload.severity ?? "unknown").toUpperCase()} ${payload.rule_id ?? "detection"} detection. ` +
    `Request ${request || "unknown"}, HTTP ${evidence.status ?? "?"}, ` +
    `incident ${id}. Real impact under investigation.`;
}

// Raw rule detections stay out of the conversation feed: the standing-watch
// and investigation agents produce the conclusions worth reading inline, while
// every detection still accumulates in state for /alerts and the unread badge.
const INLINE_FEED_KINDS: ReadonlySet<BlueNotification["kind"]> = new Set([
  "assessment",
  "watch_alert",
  "coverage_gap",
  "coverage_restored",
  "watch_error",
  "analysis_error",
]);

export function useBlueNotifications(
  addSystemEvent: (message: string) => void,
  // Gate for surfacing Blue Cell events into the conversation feed. Blue events
  // belong to Blue mode only and must never invade the Red (or Plan)
  // conversation, so the caller passes `() => mode === "blue"`. Events still
  // accumulate in state regardless, so they stay viewable in Blue mode (via
  // /alerts and the unread badge). Defaults to always-surface for tests.
  surface: () => boolean = () => true,
): BlueReviewState {
  const callback = useRef(addSystemEvent);
  callback.current = addSystemEvent;
  const surfaceRef = useRef(surface);
  surfaceRef.current = surface;
  const emit = useCallback((message: string) => {
    if (surfaceRef.current()) callback.current(message);
  }, []);
  const url = (process.env.BLUE_MONITOR_URL ?? "http://127.0.0.1:18085").replace(/\/$/, "");
  const [state, setState] = useState<BlueState>({ status: "unknown", notifications: [], unreadCount: 0, lastSequence: 0, collectorStatus: "unknown", aiStatus: "unknown", error: null });
  const cursor = useRef({ after: 0, acknowledged: 0 });
  const persist = useCallback(() => {
    try { writeBlueCursor(url, cursor.current); }
    catch (error) { setState(previous => ({ ...previous, error: `Blue cursor save failed: ${error instanceof Error ? error.message : String(error)}` })); }
  }, [url]);
  const acknowledge = useCallback(() => {
    cursor.current.acknowledged = cursor.current.after;
    setState(previous => ({ ...previous, unreadCount: 0 }));
    persist();
  }, [persist]);
  useEffect(() => {
    try { cursor.current = readBlueCursor(url); }
    catch (error) { setState(previous => ({ ...previous, error: `Blue cursor load failed: ${error instanceof Error ? error.message : String(error)}` })); }
    setState(previous => ({ ...previous, lastSequence: cursor.current.after }));
    let stopped = false;
    let polling = false;
    let connected = false;
    let disconnected = false;
    let failureStreak = 0;
    let nextPollAt = 0;
    const revisions = new Set<string>();
    // Refill the recent local review window after restart without re-emitting
    // already-seen notifications into the conversation.
    let after = Math.max(0, cursor.current.after - RETAINED_LIMIT);
    async function poll(): Promise<void> {
      if (stopped || polling || Date.now() < nextPollAt) return;
      polling = true;
      const inline: BlueNotification[] = [];
      let inlineCount = 0;
      try {
        for (let pageNumber = 0; pageNumber < 10 && !stopped; pageNumber++) {
          // Existing monitor fetch policy: bounded timeout and retry on the next poll.
          const response = await fetch(`${url}/notifications?after=${after}&limit=${PAGE_LIMIT}`, { signal: AbortSignal.timeout(3000), redirect: "error" });
          if (!response.ok) throw new DOMException(`Blue monitor HTTP ${response.status}`, "NetworkError");
          const page = pageSchema.parse(await response.json());
          if (stopped) return;
          connected = true;
          disconnected = false;
          failureStreak = 0;
          nextPollAt = 0;
          const highWater = page.latest_seq ?? (after >= cursor.current.after ? page.next_after : undefined);
          if (highWater !== undefined && highWater < cursor.current.after) {
            cursor.current = { after: 0, acknowledged: 0 };
            after = 0;
            revisions.clear();
            inline.length = 0;
            inlineCount = 0;
            setState(previous => ({ ...previous, notifications: [], unreadCount: 0, collectorStatus: "gap", aiStatus: "unknown", lastSequence: 0 }));
            emit("[Blue Cell] Receiver sequence reset; observation continuity needs review.");
            persist();
            continue;
          }
          const previousAfter = cursor.current.after;
          const retained: BlueNotification[] = [];
          let collectorStatus: BlueState["collectorStatus"] | undefined;
          let aiStatus: BlueState["aiStatus"] | undefined;
          for (const notification of page.notifications.sort((a, b) => a.seq - b.seq)) {
            if (notification.seq <= after) continue;
            after = notification.seq;
            const revision = JSON.stringify([notification.payload.id, notification.kind, notification.payload.revision ?? notification.payload]);
            if (revisions.has(revision)) continue;
            revisions.add(revision);
            if (revisions.size > RETAINED_LIMIT) {
              const oldest = revisions.values().next().value;
              if (oldest !== undefined) revisions.delete(oldest);
            }
            if (notification.seq > previousAfter && INLINE_FEED_KINDS.has(notification.kind)) {
              if (inline.length === INLINE_LIMIT) inline.shift();
              inline.push(notification);
              inlineCount++;
            }
            retained.push(notification);
            if (notification.kind === "coverage_gap") collectorStatus = "gap";
            else if (notification.kind === "coverage_restored") collectorStatus = "healthy";
            if (notification.kind === "watch_error" || notification.kind === "analysis_error") aiStatus = "error";
            else if (notification.kind === "assessment" || notification.kind === "watch_alert") aiStatus = "healthy";
          }
          cursor.current.after = Math.max(previousAfter, after);
          const lastSequence = cursor.current.after;
          const acknowledged = cursor.current.acknowledged;
          setState(previous => ({ ...previous, status: "connected", error: null, lastSequence,
            notifications: retained.length ? [...previous.notifications, ...retained].slice(-RETAINED_LIMIT) : previous.notifications,
            unreadCount: previous.unreadCount + retained.filter((notice) => notice.seq > acknowledged).length,
            collectorStatus: collectorStatus ?? previous.collectorStatus,
            aiStatus: aiStatus ?? previous.aiStatus,
          }));
          if (lastSequence !== previousAfter) persist();
          if (!page.has_more) {
            after = lastSequence;
            break;
          }
        }
      } catch (error) {
        if (stopped) return;
        const message = blueDisplayText(error instanceof Error ? error.message : String(error), 160);
        setState(previous => ({ ...previous, status: connected ? "disconnected" : "unavailable", error: message, collectorStatus: "unknown", aiStatus: "unknown" }));
        if (connected && !disconnected) emit(`[Blue Cell] Monitor disconnected: ${message}`);
        disconnected = true;
        // The Blue stack is optional. Bound retries when it is unavailable;
        // keep the existing overlap guard and restore 1 s polling on success.
        failureStreak = Math.min(failureStreak + 1, 7);
        if (failureStreak >= 2) {
          nextPollAt = Date.now() + Math.min(1000 * 2 ** (failureStreak - 2), 30000);
        }
      } finally {
        if (!stopped) {
          if (inlineCount > inline.length) emit(`[Blue Cell] ${inlineCount - inline.length} earlier updates are in /alerts.`);
          for (const notification of inline) emit(formatBlueNotification(notification));
        }
        polling = false;
      }
    }
    void poll();
    const timer = setInterval(() => { void poll(); }, 1000);
    return () => { stopped = true; clearInterval(timer); };
  }, [url, persist]);
  return { ...state, acknowledge };
}

export function formatBlueNotificationDetails({ seq, kind, payload }: BlueNotification): string {
  const evidence = payload.evidence;
  const request = [evidence?.method, evidence?.uri].filter(Boolean).join(" ");
  return [
    `#${seq} · ${kind.replaceAll("_", " ")}`,
    payload.start_seq !== undefined || payload.end_seq !== undefined ? `  Event window: ${payload.start_seq ?? "?"}–${payload.end_seq ?? "?"}` : "",
    evidence?.event_seqs?.length ? `  Evidence events: ${sequenceList(evidence.event_seqs)}` : "",
    request || evidence?.status !== undefined ? `  Observed request: ${request || "unknown"} · HTTP ${evidence?.status ?? "?"}` : "",
    evidence?.message_excerpt ? `  Log excerpt: ${evidence.message_excerpt}` : "",
    payload.analysis ? `  Assessment: ${payload.analysis}` : "",
    payload.reason ? `  Reason: ${payload.reason}` : "",
    payload.error ? `  Error: ${payload.error}` : "",
    payload.counters ? `  Counters: ${formatCounters(payload.counters)}` : "",
  ].filter(Boolean).join("\n");
}
