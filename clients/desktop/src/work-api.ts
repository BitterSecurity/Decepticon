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
export type RoeCandidate = { id: string; work_id: string; version: number; document_text: string; sha256: string; policy_sha256: string; source_turn_id: string | null; source_workflow_revision: string | null };

type DemoRecord = { work: Work; first: FirstMessage; turns?: IntakeTurn[] };
const DEMO_KEY = "decepticon-desktop-work-demo-v1";

export const workDemo = !nativeDesktop() && import.meta.env.DEV;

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
  const first: IntakeTurn = { sequence: 1, id: record.first.id, work_id: id, request_id: record.first.request_id, user_content: record.first.content, assistant_content: null, state: "pending", created_at: record.first.created_at };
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
  const turn: IntakeTurn = { sequence: 2 + (record.turns?.length ?? 0), id: crypto.randomUUID(), work_id: id, request_id: requestId, user_content: text, assistant_content: null, state: "pending", created_at: new Date().toISOString() };
  record.turns = [...(record.turns ?? []), turn];
  saveDemo(records);
  return turn;
}

export async function proposeRoe(id: string, draft: ScopeDraft): Promise<RoeCandidate> {
  if (nativeDesktop()) return invoke<RoeCandidate>("work_roe_propose", { id, draft });
  throw new Error("RoE candidate review requires the native desktop app.");
}

export async function latestRoe(id: string): Promise<RoeCandidate | null> {
  if (nativeDesktop()) return invoke<RoeCandidate | null>("work_roe_latest", { id });
  requireDemo();
  return null;
}
