import { invoke } from "@tauri-apps/api/core";

export type Work = { id: string; title: string; state: "provisioning" | "interviewing" | "approval_pending" | "approved" | "needs_attention"; created_at: string };
export type FirstMessage = { id: string; work_id: string; request_id: string; content: string; created_at: string };
export type IntakeTurn = { sequence: number; id: string; work_id: string; request_id: string; user_content: string; assistant_content: string | null; state: string; created_at: string };

type Record = { work: Work; first: FirstMessage; turns: IntakeTurn[] };
const KEY = "decepticon-desktop-preview-v1";
const native = () => "__TAURI_INTERNALS__" in window;
export const browserPreview = !native() && import.meta.env.DEV;
async function previewDelay() {
  if (!browserPreview) return;
  const delay = Math.min(2000, Math.max(0, Number(new URLSearchParams(location.search).get("previewDelayMs")) || 0));
  if (delay) await new Promise(resolve => setTimeout(resolve, delay));
}

function records(): Record[] {
  if (!browserPreview) throw new Error("Open the native app to read local works.");
  try {
    const saved = JSON.parse(sessionStorage.getItem(KEY) ?? "[]") as unknown;
    return Array.isArray(saved) ? saved as Record[] : [];
  } catch { return []; }
}
function save(items: Record[]) { sessionStorage.setItem(KEY, JSON.stringify(items)); }

export async function listWorks(): Promise<Work[]> {
  if (native()) {
    const all: Work[] = [];
    for (;;) {
      const page = await invoke<Work[]>("work_list", { offset: all.length });
      all.push(...page);
      if (page.length < 100) return all;
    }
  }
  return records().map(item => item.work);
}
export async function firstMessage(id: string): Promise<FirstMessage> {
  if (native()) return invoke("work_first_message", { id });
  const found = records().find(item => item.work.id === id);
  if (!found) throw new Error("Work not found in this browser tab.");
  return found.first;
}
export async function createWork(requestId: string, first: string): Promise<Work> {
  if (native()) return invoke("work_create", { requestId, firstMessage: first });
  await previewDelay();
  const items = records();
  const existing = items.find(item => item.first.request_id === requestId);
  if (existing) return existing.work;
  const now = new Date().toISOString();
  const id = `preview-${crypto.randomUUID()}`;
  const work: Work = { id, title: first.trim().slice(0, 72), state: "provisioning", created_at: now };
  items.unshift({ work, first: { id: crypto.randomUUID(), work_id: id, request_id: requestId, content: first, created_at: now }, turns: [] });
  save(items);
  return work;
}
export async function provisionWork(id: string): Promise<Work> {
  if (native()) return invoke("work_provision", { id });
  const items = records();
  const found = items.find(item => item.work.id === id);
  if (!found) throw new Error("Work not found in this browser tab.");
  found.work.state = "interviewing";
  save(items);
  return found.work;
}
export async function sendTurn(id: string, requestId: string, content: string): Promise<IntakeTurn> {
  if (native()) return invoke("work_intake_send", { id, requestId, content });
  await previewDelay();
  const items = records();
  const found = items.find(item => item.work.id === id);
  if (!found) throw new Error("Work not found in this browser tab.");
  const existing = found.turns.find(turn => turn.request_id === requestId);
  if (existing) return existing;
  const turn: IntakeTurn = { sequence: found.turns.length + 1, id: crypto.randomUUID(), work_id: id, request_id: requestId, user_content: content, assistant_content: null, state: "pending", created_at: new Date().toISOString() };
  found.turns.push(turn);
  save(items);
  return turn;
}
export async function timeline(id: string): Promise<IntakeTurn[]> {
  if (!native()) return records().find(item => item.work.id === id)?.turns ?? [];
  const turns: IntakeTurn[] = [];
  let after = 0;
  for (;;) {
    const page = await invoke<IntakeTurn[]>("work_timeline", { id, afterSequence: after });
    if (!page.length) return turns;
    if (page[0].sequence <= after) throw new Error("Saved timeline did not advance.");
    turns.push(page[0]);
    after = page[0].sequence;
  }
}

export type IntakeStatus = { configured: boolean };
export async function intakeStatus(): Promise<IntakeStatus> {
  if (!native()) return { configured: false };
  return invoke("work_intake_status");
}
export async function latestTurn(id: string, sequence: number): Promise<IntakeTurn | null> {
  if (!native()) return records().find(item => item.work.id === id)?.turns.find(turn => turn.sequence === sequence) ?? null;
  return invoke("work_latest_turn", { id, sequence });
}

export type ScopeDraft = {
  client: string; authorization_reference: string; start_date: string; end_date: string;
  testing_window: string; engagement_type: string; in_scope: string[]; out_of_scope: string[];
  authorized_windows: [string, string][]; prohibited_actions: string[]; permitted_actions: string[];
};
export type RoePreview = {
  id: string; version: number; context_turn_sequence: number; sha256: string;
  policy_sha256: string; document: { [key: string]: unknown };
};
export type RoeReceipt = {
  candidate_id: string; sha256: string; policy_sha256: string; publication_state: string;
  context_turn_sequence: number; operator_action_id: string;
};
export async function proposeRoe(id: string, draft: ScopeDraft): Promise<RoePreview> {
  if (!native()) throw new Error("RoE approval requires the native app.");
  return invoke("work_roe_propose", { id, draft });
}
export async function latestRoe(id: string): Promise<RoePreview | null> {
  if (!native()) return null;
  return invoke("work_roe_latest", { id });
}
export async function roeReceipt(id: string): Promise<RoeReceipt | null> {
  if (!native()) return null;
  return invoke("work_roe_receipt", { id });
}
export async function approveRoe(id: string, candidateId: string, displayedSha: string): Promise<RoeReceipt | null> {
  if (!native()) throw new Error("RoE approval requires the native app.");
  return invoke("work_roe_approve", { id, candidateId, displayedSha });
}
