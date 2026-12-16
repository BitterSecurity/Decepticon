import { invoke } from "@tauri-apps/api/core";
import { nativeDesktop } from "./quantum";

export type WorkState = "provisioning" | "interviewing" | "needs_attention";
export type Work = { id: string; title: string; state: WorkState; created_at: string };
export type FirstMessage = { id: string; work_id: string; request_id: string; content: string; created_at: string };
export type IntakeTurn = { sequence: number; id: string; work_id: string; request_id: string; user_content: string; assistant_content: string | null; state: "pending" | "running" | "uncertain" | "blocked" | "completed"; created_at: string };
export type ScopeDraft = {
  client: string; authorization_reference: string; start_date: string; end_date: string;
  testing_window: string; engagement_type: string; in_scope: string[]; out_of_scope: string[];
  authorized_windows: [string, string][]; prohibited_actions: string[]; permitted_actions: string[];
};
export type RoeCandidate = { id: string; work_id: string; version: number; document_text: string; sha256: string; policy_sha256: string; source_turn_id: string | null; source_workflow_revision: string | null; context_turn_sequence: number | null };
export type RoeApproval = { candidate_id: string; sha256: string; policy_sha256: string; publication_state: "pending" | "approved" | "needs_attention" };
export type RunSnapshot = { intent_id: string; client_request_id: string; generation: string | null; state: "pending" | "claimed" | "needs_attention" | "ended" };
export type RunHistoryEntry = RunSnapshot & { sequence: number; created_at: string };
export type RunEventData =
  | { type: "assistant"; role: string; text: string }
  | { type: "progress"; role: string; summary: string }
  | { type: "specialist"; agent: string; session_id: string; phase: "started" | "ended" }
  | { type: "finding"; id: string; title: string; severity: string; revision?: number }
  | { type: "evidence"; id: string; label: string; finding_id?: string; revision?: number }
  | { type: "browser_frame"; sha256: string; bytes: number }
  | { type: "status"; state: string };
export type RunEvent = { sequence: number; data: RunEventData; created_at: string };
export type RunObservation = { run: RunSnapshot | null; events: RunEvent[] };
export type EvidenceDetail = { id: string; finding_id: string; revision: number; path: string; sha256: string; text: string | null; data_b64: string | null };
export type BrowserFrameDetail = { event_sequence: number; sha256: string; bytes: number; width: number; height: number; data_b64: string; created_at: string };
export type FindingDetail = { id: string; revision: number; label: string; title: string; severity: string; markdown: string; content_hash: string };
export type InstrumentSelection = { revision: number; browser_enabled: boolean };
const DEMO_INSTRUMENT_KEY = "decepticon-desktop-instrument-preview-v1";
function demoInstrumentSelection(id: string): InstrumentSelection {
  try {
    const saved = JSON.parse(sessionStorage.getItem(`${DEMO_INSTRUMENT_KEY}:${id}`) ?? "null") as InstrumentSelection | null;
    if (saved && Number.isInteger(saved.revision) && typeof saved.browser_enabled === "boolean") return saved;
  } catch { /* A damaged preview value starts with the default selection. */ }
  return { revision: 0, browser_enabled: false };
}
export async function instrumentSelection(id: string): Promise<InstrumentSelection> {
  if (nativeDesktop()) return invoke<InstrumentSelection>("work_instrument_get", { id });
  requireDemo();
  return demoInstrumentSelection(id);
}
export async function setInstrumentSelection(id: string, requestId: string, expectedRevision: number, browserEnabled: boolean): Promise<InstrumentSelection> {
  if (nativeDesktop()) return invoke<InstrumentSelection>("work_instrument_set", { id, requestId, expectedRevision, browserEnabled });
  requireDemo();
  const current = await instrumentSelection(id);
  if (current.revision !== expectedRevision) throw new Error("Instrument selection changed. Review it again.");
  const next = { revision: current.revision + 1, browser_enabled: browserEnabled };
  sessionStorage.setItem(`${DEMO_INSTRUMENT_KEY}:${id}`, JSON.stringify(next));
  return next;
}
export type RunStartStatus =
  | { state: "preparing"; request_id: string }
  | { state: "claimed"; request_id: string; intent_id: string }
  | { state: "rejected"; request_id: string; code: string }
  | { state: "unknown"; request_id: string };

export async function startRun(id: string, requestId: string, candidateId: string, displayedSha: string, selectionRevision: number): Promise<RunStartStatus> {
  if (nativeDesktop()) return invoke<RunStartStatus>("work_run_start", { id, requestId, candidateId, displayedSha, selectionRevision });
  throw new Error("Start requires the native desktop app.");
}

export async function startRunStatus(id: string, requestId: string): Promise<RunStartStatus> {
  if (nativeDesktop()) return invoke<RunStartStatus>("work_run_start_status", { id, requestId });
  throw new Error("Run status requires the native desktop app.");
}

export async function observeRun(id: string, afterSequence = 0, limit = 4, intentId?: string): Promise<RunObservation> {
  if (nativeDesktop()) return invoke<RunObservation>("work_run_observe", { id, afterSequence, limit, intentId });
  requireDemo();
  if ((activityPreview || findingPreview) && demoRecords().some(record => record.work.id === id)) {
    const events: RunEvent[] = [
      ...(activityPreview ? [
        { sequence: 1, data: { type: "specialist", agent: "recon", session_id: "a1b2c3d4e5f6", phase: "started" } as RunEventData, created_at: "2026-12-16T00:00:00Z" },
        { sequence: 2, data: { type: "specialist", agent: "recon", session_id: "a1b2c3d4e5f6", phase: "ended" } as RunEventData, created_at: "2026-12-16T00:01:00Z" },
      ] : []),
      ...(findingPreview ? [
        { sequence: 3, data: { type: "finding", id: "11111111-1111-4111-8111-111111111111", title: "Preview finding", severity: "medium", revision: 1 } as RunEventData, created_at: "2026-12-16T00:02:00Z" },
        { sequence: 4, data: { type: "evidence", id: "visual-preview-only", label: "findings/evidence/preview.txt", finding_id: "11111111-1111-4111-8111-111111111111", revision: 1 } as RunEventData, created_at: "2026-12-16T00:02:01Z" },
        { sequence: 5, data: { type: "evidence", id: "visual-image-preview-only", label: "findings/evidence/preview.png", finding_id: "11111111-1111-4111-8111-111111111111", revision: 1 } as RunEventData, created_at: "2026-12-16T00:02:02Z" },
      ] : []),
    ];
    const target = intentId ?? "visual-preview-only";
    if (target === "visual-preview-previous") return { run: { intent_id: target, client_request_id: "visual-preview-previous", generation: target, state: "ended" }, events: [{ sequence: 100, data: { type: "finding", id: "22222222-2222-4222-8222-222222222222", title: "Earlier preview finding", severity: "low", revision: 1 }, created_at: "2026-12-15T00:02:00Z" }].filter(event => event.sequence > afterSequence).slice(0, limit) as RunEvent[] };
    if (target !== "visual-preview-only") throw new Error("Run not found in this work.");
    return { run: { intent_id: target, client_request_id: "visual-preview-only", generation: target, state: "ended" }, events: events.filter(event => event.sequence > afterSequence).slice(0, limit) };
  }
  return { run: null, events: [] };
}

export async function runHistory(id: string, beforeSequence?: number, limit = 20): Promise<RunHistoryEntry[]> {
  if (nativeDesktop()) return invoke<RunHistoryEntry[]>("work_run_history", { id, beforeSequence, limit });
  requireDemo();
  if (!(activityPreview || findingPreview) || !demoRecords().some(record => record.work.id === id)) return [];
  return [
    { sequence: 2, intent_id: "visual-preview-only", client_request_id: "visual-preview-only", generation: "visual-preview-only", state: "ended", created_at: "2026-12-16T00:00:00Z" },
    { sequence: 1, intent_id: "visual-preview-previous", client_request_id: "visual-preview-previous", generation: "visual-preview-previous", state: "ended", created_at: "2026-12-15T00:00:00Z" },
  ].filter(run => beforeSequence === undefined || run.sequence < beforeSequence).slice(0, limit) as RunHistoryEntry[];
}

export async function evidenceDetail(id: string, eventSequence: number): Promise<EvidenceDetail | null> {
  if (nativeDesktop()) return invoke<EvidenceDetail | null>("work_evidence_detail", { id, eventSequence });
  requireDemo();
  if (findingPreview && eventSequence === 4 && demoRecords().some(record => record.work.id === id)) {
    return { id: "visual-preview-only", finding_id: "11111111-1111-4111-8111-111111111111", revision: 1, path: "findings/evidence/preview.txt", sha256: "visual-preview-only", text: "Synthetic evidence preview. No sandbox file was read.", data_b64: null };
  }
  if (findingPreview && eventSequence === 5 && demoRecords().some(record => record.work.id === id)) {
    return { id: "visual-image-preview-only", finding_id: "11111111-1111-4111-8111-111111111111", revision: 1, path: "findings/evidence/preview.png", sha256: "visual-preview-only", text: null, data_b64: "iVBORw0KGgoAAAANSUhEUgAAAKAAAABICAYAAABx2P7CAAAAxUlEQVR42u3SMREAIAwEwXigookoKnRjCAykzwyzxRn43xgzr9RVGEEACkAJQAEoASgAJQAFoASgAJQAFIASgAJQAlAAVp219WkACkAAAQRQAAIIIIACEEAAARSAAAIIoAB0FIAACkABCKAAFIAACkABCKAAFIAACkABCKAAFIAACkABCCCAAApAAAEEUAACCCCAAlACUABKAApACUABKAEoACUABaAEoACUABSAAtAI6usBVy+FFEaRDlgAAAAASUVORK5CYII=" };
  }
  return null;
}

export async function browserFrameDetail(id: string, eventSequence: number): Promise<BrowserFrameDetail | null> {
  if (nativeDesktop()) return invoke<BrowserFrameDetail | null>("work_browser_frame_detail", { id, eventSequence });
  requireDemo();
  return null;
}

export async function findingDetail(id: string, eventSequence: number): Promise<FindingDetail | null> {
  if (nativeDesktop()) return invoke<FindingDetail | null>("work_finding_detail", { id, eventSequence });
  requireDemo();
  if (findingPreview && eventSequence === 100 && demoRecords().some(record => record.work.id === id)) {
    return { id: "22222222-2222-4222-8222-222222222222", revision: 1, label: "FIND-02", title: "Earlier preview finding", severity: "low", markdown: "# Earlier preview finding\n\nSynthetic history data. No target was scanned.", content_hash: "visual-preview-previous" };
  }
  if (findingPreview && eventSequence === 3 && demoRecords().some(record => record.work.id === id)) {
    return { id: "11111111-1111-4111-8111-111111111111", revision: 1, label: "FIND-01", title: "Preview finding", severity: "medium", markdown: "# Preview finding\n\nSynthetic browser layout data. No target was scanned and no finding was verified.", content_hash: "visual-preview-only" };
  }
  return null;
}

type DemoRecord = { work: Work; first: FirstMessage; turns?: IntakeTurn[]; candidate?: RoeCandidate };
const DEMO_KEY = "decepticon-desktop-work-demo-v1";

export const workDemo = !nativeDesktop() && import.meta.env.DEV;
export const activityPreview = workDemo && new URLSearchParams(window.location.search).has("activity-preview");
export const findingPreview = workDemo && new URLSearchParams(window.location.search).has("findings-preview");
export const browserPreview = workDemo && new URLSearchParams(window.location.search).has("browser-preview");

function demoRecords(): DemoRecord[] {
  try {
    const value = JSON.parse(sessionStorage.getItem(DEMO_KEY) ?? "[]") as unknown;
    return Array.isArray(value) ? value as DemoRecord[] : [];
  } catch { return []; }
}

function saveDemo(records: DemoRecord[]) { sessionStorage.setItem(DEMO_KEY, JSON.stringify(records)); }

function requireDemo(): void {
  if (!workDemo) throw new Error("Open the native desktop app to use local works.");
}

export async function listWorks(offset = 0, limit = 100): Promise<Work[]> {
  if (nativeDesktop()) return invoke<Work[]>("work_list", { offset, limit });
  requireDemo();
  return demoRecords().map(record => record.work).sort((a, b) => b.created_at.localeCompare(a.created_at)).slice(offset, offset + limit);
}

export async function getWork(id: string): Promise<Work> {
  if (nativeDesktop()) return invoke<Work>("work_get", { id });
  requireDemo();
  const record = demoRecords().find(item => item.work.id === id);
  if (!record) throw new Error("This preview work is no longer available.");
  return record.work;
}

export async function getFirstMessage(id: string): Promise<FirstMessage> {
  if (nativeDesktop()) return invoke<FirstMessage>("work_first_message", { id });
  requireDemo();
  const record = demoRecords().find(item => item.work.id === id);
  if (!record) throw new Error("This preview message is no longer available.");
  return record.first;
}

export async function createWork(requestId: string, firstMessage: string): Promise<Work> {
  if (nativeDesktop()) return invoke<Work>("work_create", { requestId, firstMessage });
  requireDemo();
  const records = demoRecords();
  const existing = records.find(item => item.first.request_id === requestId);
  if (existing) {
    if (existing.first.content !== firstMessage) throw new Error("This request ID belongs to another message.");
    return existing.work;
  }
  const content = firstMessage.trim();
  if (!content || new TextEncoder().encode(firstMessage).length > 1_048_576) throw new Error("Enter a message up to 1 MiB.");
  const now = new Date().toISOString();
  const id = `work-${crypto.randomUUID()}`;
  const title = Array.from(firstMessage.split(/\p{White_Space}+/u).filter(Boolean).join(" ")).slice(0, 80).join("");
  const work: Work = { id, title, state: "provisioning", created_at: now };
  records.unshift({ work, first: { id: crypto.randomUUID(), work_id: id, request_id: requestId, content: firstMessage, created_at: now } });
  saveDemo(records);
  return work;
}

export async function provisionWork(id: string): Promise<Work> {
  if (nativeDesktop()) return invoke<Work>("work_provision", { id });
  requireDemo();
  const records = demoRecords();
  const record = records.find(item => item.work.id === id);
  if (!record) throw new Error("This preview work is no longer available.");
  record.work = { ...record.work, state: "interviewing" };
  saveDemo(records);
  return record.work;
}

export async function intakeTimeline(id: string, afterSequence = 0, limit = 1): Promise<IntakeTurn[]> {
  if (nativeDesktop()) return invoke<IntakeTurn[]>("work_timeline", { id, afterSequence, limit });
  requireDemo();
  const record = demoRecords().find(item => item.work.id === id);
  if (!record) throw new Error("This preview work is no longer available.");
  const first: IntakeTurn = { sequence: 1, id: record.first.id, work_id: id, request_id: record.first.request_id, user_content: record.first.content, assistant_content: "I can help prepare this work. Tell me the client, authorization reference, exact targets, exclusions, and testing window. The browser preview cannot approve scope or run tools.", state: "completed", created_at: record.first.created_at };
  return [first, ...(record.turns ?? [])].filter(turn => turn.sequence > afterSequence).slice(0, limit);
}

export async function sendIntakeTurn(id: string, requestId: string, text: string): Promise<IntakeTurn> {
  if (nativeDesktop()) return invoke<IntakeTurn>("work_intake_send", { id, requestId, text });
  requireDemo();
  const records = demoRecords();
  const record = records.find(item => item.work.id === id);
  if (!record) throw new Error("This preview work is no longer available.");
  if (record.work.state !== "interviewing") throw new Error("Prepare this work before continuing.");
  const existing = (record.turns ?? []).find(turn => turn.request_id === requestId);
  if (existing) {
    if (existing.user_content !== text) throw new Error("This request ID belongs to another message.");
    return existing;
  }
  if (!text.trim() || new TextEncoder().encode(text).length > 1_048_576) throw new Error("Enter a message up to 1 MiB.");
  const turn: IntakeTurn = { sequence: 2 + (record.turns?.length ?? 0), id: crypto.randomUUID(), work_id: id, request_id: requestId, user_content: text, assistant_content: "Saved in this browser preview. Add any missing boundaries, then inspect the scope review panel. The native coordinator performs the real extraction and validation.", state: "completed", created_at: new Date().toISOString() };
  record.turns = [...(record.turns ?? []), turn];
  saveDemo(records);
  return turn;
}

export async function proposeRoe(id: string, draft: ScopeDraft): Promise<RoeCandidate> {
  if (nativeDesktop()) return invoke<RoeCandidate>("work_roe_propose", { id, draft });
  requireDemo();
  const records = demoRecords();
  const record = records.find(item => item.work.id === id);
  if (!record) throw new Error("This preview work is no longer available.");
  if (!draft.in_scope.length || !draft.authorized_windows.length) throw new Error("Add a target and testing window for the visual preview.");
  const entries = (targets: string[]) => targets.map(target => ({ target, type: "target" }));
  const document_text = JSON.stringify({ engagement_name: id, client: draft.client, authorization_reference: draft.authorization_reference, start_date: draft.start_date, end_date: draft.end_date, engagement_type: draft.engagement_type, testing_window: draft.testing_window, in_scope: entries(draft.in_scope), out_of_scope: entries(draft.out_of_scope), prohibited_actions: draft.prohibited_actions, permitted_actions: draft.permitted_actions, machine_enforcement: { in_scope: draft.in_scope, out_of_scope: draft.out_of_scope, authorized_windows: draft.authorized_windows } });
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(document_text));
  const sha256 = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
  const candidate: RoeCandidate = { id: crypto.randomUUID(), work_id: id, version: (record.candidate?.version ?? 0) + 1, document_text, sha256, policy_sha256: "visual-preview-only", source_turn_id: null, source_workflow_revision: null, context_turn_sequence: 1 + (record.turns?.length ?? 0) };
  record.candidate = candidate;
  saveDemo(records);
  return candidate;
}

export async function latestRoe(id: string): Promise<RoeCandidate | null> {
  if (nativeDesktop()) return invoke<RoeCandidate | null>("work_roe_latest", { id });
  requireDemo();
  return demoRecords().find(item => item.work.id === id)?.candidate ?? null;
}

export async function roeApproval(id: string): Promise<RoeApproval | null> {
  if (nativeDesktop()) return invoke<RoeApproval | null>("work_roe_approval", { id });
  requireDemo();
  return null;
}

export async function approveRoe(id: string, candidateId: string, displayedSha: string): Promise<RoeApproval> {
  if (nativeDesktop()) return invoke<RoeApproval>("work_roe_approve", { id, candidateId, displayedSha });
  throw new Error("RoE approval requires the native desktop app.");
}
