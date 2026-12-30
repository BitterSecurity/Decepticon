import { invoke } from "@tauri-apps/api/core";

export type Work = { id: string; title: string; state: "provisioning" | "interviewing" | "needs_attention"; created_at: string };
export type FirstMessage = { id: string; work_id: string; request_id: string; content: string; created_at: string };
export type IntakeTurn = { sequence: number; id: string; work_id: string; request_id: string; user_content: string; assistant_content: string | null; state: string; created_at: string };
export type IntakeStatus = { configured: boolean };
export type ModelSettings = { base_url: string; model: string; has_key: boolean };
export type ExecutionQuestion = { id: string; question: string; header: string; options: { label: string; description: string }[]; multi_select: boolean; allow_other: boolean };
export type ExecutionContent = { type: string; content?: string; tool_name?: string | null; phase?: string; truncated?: boolean; questions?: ExecutionQuestion[]; count?: number; spent_usd?: string | number; cap_usd?: string | number; used_pct?: string | number; status?: string | null; exhausted?: boolean; kind?: string; code?: string | null; detail?: string | null; agent?: string; tool_args?: string };
export type ExecutionEvent = { sequence: number; kind: string; created_at: string; content: ExecutionContent };
export type ExecutionRecord = { status: string | null; events: ExecutionEvent[] };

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
export async function intakeStatus(): Promise<IntakeStatus> {
  if (native()) return invoke("work_intake_status");
  return { configured: false };
}
export async function modelSettings(): Promise<ModelSettings | null> {
  return native() ? invoke("model_settings") : null;
}
export async function saveModel(baseUrl: string, model: string, apiKey: string): Promise<ModelSettings> {
  if (!native()) throw new Error("Open the native app to connect a model.");
  return invoke("model_save", { baseUrl, model, apiKey: apiKey || null });
}

export async function intakeTurn(id: string, sequence: number): Promise<IntakeTurn | null> {
  if (native()) return invoke("work_intake_turn", { id, sequence });
  return records().find(item => item.work.id === id)?.turns.find(turn => turn.sequence === sequence) ?? null;
}
export async function executionRecord(id: string): Promise<ExecutionRecord> {
  if (native()) return invoke("work_execution_record", { id });
  return { status: null, events: [] };
}
