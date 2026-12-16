import { useEffect, useRef, useState, type FormEvent } from "react";
import { approveRoe, latestRoe, proposeRoe, roeApproval, type RoeApproval, type RoeCandidate, type ScopeDraft } from "./work-api";

const emptyDraft: ScopeDraft = {
  client: "", authorization_reference: "", start_date: "", end_date: "",
  testing_window: "", engagement_type: "external",
  in_scope: [], out_of_scope: [], authorized_windows: [], prohibited_actions: [], permitted_actions: [],
};
type UnsavedScope = { draft: ScopeDraft; windowStart: string; windowEnd: string };
const unsavedByWork = new Map<string, UnsavedScope>();
const lines = (text: string) => text.split(/\r?\n/).map(item => item.trim()).filter(Boolean);
const joined = (items: string[]) => items.join("\n");
function localDateTime(value: string): string {
  if (!value) return "";
  const instant = new Date(value);
  if (Number.isNaN(instant.getTime())) throw new Error("Enter a valid local testing time.");
  const roundTrip = `${instant.getFullYear()}-${String(instant.getMonth() + 1).padStart(2, "0")}-${String(instant.getDate()).padStart(2, "0")}T${String(instant.getHours()).padStart(2, "0")}:${String(instant.getMinutes()).padStart(2, "0")}`;
  if (roundTrip !== value) throw new Error("This local time does not exist in the current timezone. Choose another time.");
  const eastMinutes = -instant.getTimezoneOffset();
  const sign = eastMinutes < 0 ? "-" : "+";
  const hours = String(Math.floor(Math.abs(eastMinutes) / 60)).padStart(2, "0");
  const minutes = String(Math.abs(eastMinutes) % 60).padStart(2, "0");
  return `${value}:00${sign}${hours}:${minutes}`;
}

function reviewedFields(candidate: RoeCandidate): ScopeDraft | null {
  try {
    const document = JSON.parse(candidate.document_text) as Record<string, unknown>;
    const machine = document.machine_enforcement as Record<string, unknown>;
    const targets = (field: string) => (document[field] as { target: string }[]).map(item => item.target);
    return {
      client: String(document.client), authorization_reference: String(document.authorization_reference),
      start_date: String(document.start_date), end_date: String(document.end_date),
      testing_window: String(document.testing_window), engagement_type: String(document.engagement_type),
      in_scope: targets("in_scope"), out_of_scope: targets("out_of_scope"),
      authorized_windows: machine.authorized_windows as [string, string][],
      prohibited_actions: document.prohibited_actions as string[], permitted_actions: document.permitted_actions as string[],
    };
  } catch { return null; }
}

export function RoeReviewCard({ workId, completedTurnId, latestTurnSequence, hasPendingTurn, onCandidateChange, onApprovalChange, previewOnly = false }: { workId: string; completedTurnId: string | null; latestTurnSequence: number | null; hasPendingTurn: boolean; onCandidateChange?: (candidate: RoeCandidate | null) => void; onApprovalChange?: (approval: RoeApproval | null | undefined) => void; previewOnly?: boolean }) {
  const [draft, setDraft] = useState<ScopeDraft>(() => unsavedByWork.get(workId)?.draft ?? emptyDraft);
  const [windowStart, setWindowStart] = useState(() => unsavedByWork.get(workId)?.windowStart ?? "");
  const [windowEnd, setWindowEnd] = useState(() => unsavedByWork.get(workId)?.windowEnd ?? "");
  const [candidate, setCandidate] = useState<RoeCandidate | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [approval, setApproval] = useState<RoeApproval | null | undefined>(undefined);
  const [confirming, setConfirming] = useState(false);
  const editGeneration = useRef(0);
  const baseGeneration = useRef(0);
  const displayedCandidateId = useRef<string | null>(null);
  const staleCandidate = candidate && (candidate.context_turn_sequence === null || latestTurnSequence !== candidate.context_turn_sequence || hasPendingTurn);
  const approvedCandidate = candidate && approval?.candidate_id === candidate.id && approval.sha256 === candidate.sha256 && approval.publication_state === "approved";
  useEffect(() => { onCandidateChange?.(candidate); }, [candidate, onCandidateChange]);
  useEffect(() => { onApprovalChange?.(approval); }, [approval, onApprovalChange]);
  useEffect(() => {
    let alive = true;
    setApproval(undefined); setConfirming(false);
    void roeApproval(workId).then(value => { if (alive) setApproval(value); }).catch(cause => { if (alive) { setApproval(undefined); setError(`Approval status unavailable: ${String(cause)}`); } });
    return () => { alive = false; };
  }, [workId]);
  useEffect(() => {
    let alive = true;
    const initialGeneration = ++editGeneration.current;
    baseGeneration.current = initialGeneration;
    displayedCandidateId.current = null;
    const unsaved = unsavedByWork.get(workId);
    setCandidate(null); setDraft(unsaved?.draft ?? emptyDraft); setWindowStart(unsaved?.windowStart ?? ""); setWindowEnd(unsaved?.windowEnd ?? ""); setError(""); setLoading(true);
    let attempts = 0;
    const timer = window.setInterval(() => { if (++attempts <= 50) void readLatest(); else window.clearInterval(timer); }, 3000);
    async function readLatest() {
      if (!alive || editGeneration.current !== initialGeneration) { window.clearInterval(timer); return; }
      try {
        const value = await latestRoe(workId);
        if (!alive || editGeneration.current !== initialGeneration) return;
        if (value && !unsavedByWork.has(workId)) {
          displayedCandidateId.current = value.id;
          setCandidate(value);
          const fields = reviewedFields(value);
          if (fields) setDraft(fields);
          window.clearInterval(timer);
        }
      } catch (cause) { if (alive) setError(String(cause)); window.clearInterval(timer); }
      finally { if (alive) setLoading(false); }
    }
    void readLatest();
    return () => { alive = false; window.clearInterval(timer); };
  }, [workId]);
  useEffect(() => {
    if (!completedTurnId) return;
    let alive = true;
    let attempts = 0;
    const timer = window.setInterval(() => { if (++attempts <= 50) void refresh(); else window.clearInterval(timer); }, 3000);
    async function refresh() {
      if (!alive || editGeneration.current !== baseGeneration.current) { window.clearInterval(timer); return; }
      try {
        const value = await latestRoe(workId);
        if (!alive || editGeneration.current !== baseGeneration.current || !value) return;
        if (value.id !== displayedCandidateId.current && !unsavedByWork.has(workId)) {
          displayedCandidateId.current = value.id;
          setCandidate(value);
          const fields = reviewedFields(value);
          if (fields) setDraft(fields);
        }
        if (value.source_turn_id === completedTurnId || value.source_turn_id === null) window.clearInterval(timer);
      } catch { window.clearInterval(timer); }
    }
    void refresh();
    return () => { alive = false; window.clearInterval(timer); };
  }, [workId, completedTurnId]);
  function edit<K extends keyof ScopeDraft>(key: K, value: ScopeDraft[K]) {
    ++editGeneration.current;
    setDraft(current => { const next = { ...current, [key]: value }; unsavedByWork.set(workId, { draft: next, windowStart, windowEnd }); return next; });
    setCandidate(null);
    setConfirming(false);
  }
  function editWindow(start: string, end: string) {
    ++editGeneration.current;
    unsavedByWork.set(workId, { draft, windowStart: start, windowEnd: end });
    setWindowStart(start); setWindowEnd(end); setCandidate(null);
    setConfirming(false);
  }
  async function confirmApproval() {
    if (!candidate || staleCandidate || previewOnly || busy || (approval !== null && !(approval?.publication_state === "pending" && approval.candidate_id === candidate.id && approval.sha256 === candidate.sha256))) return;
    const id = candidate.id;
    const digest = candidate.sha256;
    setBusy(true); setConfirming(false); setError("");
    try {
      await approveRoe(workId, id, digest);
    } catch (cause) {
      setError(`${String(cause)} Approval status is being checked before retry.`);
    } finally {
      try { setApproval(await roeApproval(workId)); }
      catch (cause) { setApproval(undefined); setError(`${String(cause)} Approval status is unknown. Reopen this work before retrying.`); }
      setBusy(false);
    }
  }
  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError("");
    const submittedGeneration = ++editGeneration.current;
    try {
      const windows = windowStart || windowEnd ? [[localDateTime(windowStart), localDateTime(windowEnd)] as [string, string]] : draft.authorized_windows;
      const result = await proposeRoe(workId, { ...draft, authorized_windows: windows });
      if (editGeneration.current !== submittedGeneration) return;
      unsavedByWork.delete(workId);
      setCandidate(result);
      displayedCandidateId.current = result.id;
      const fields = reviewedFields(result);
      if (fields) setDraft(fields);
      setWindowStart(""); setWindowEnd("");
    } catch (cause) { setError(String(cause)); }
    finally { setBusy(false); }
  }
  return <article className="roe-card" aria-label="Rules of engagement review">
    <div className="roe-card-head"><span>RULES OF ENGAGEMENT</span><strong>Review the scope together</strong><p>{previewOnly ? "Visual preview only. The native app performs real scope validation and approval." : "Fill gaps from the conversation, then prepare an exact local candidate. This does not grant authorization."}</p></div>
    {loading ? <p>Loading saved candidate…</p> : <form onSubmit={event => void submit(event)}><fieldset className="roe-fields" disabled={approval !== null}>
      <div className="roe-card-grid">
        <label>Client <input value={draft.client} onChange={event => edit("client", event.target.value)} required /></label>
        <label>Authorization reference <input value={draft.authorization_reference} onChange={event => edit("authorization_reference", event.target.value)} required /></label>
        <label>Start date <input type="date" value={draft.start_date} onChange={event => edit("start_date", event.target.value)} required /></label>
        <label>End date <input type="date" value={draft.end_date} onChange={event => edit("end_date", event.target.value)} required /></label>
        <label>Engagement type <select value={draft.engagement_type} onChange={event => edit("engagement_type", event.target.value)}><option value="external">External</option><option value="internal">Internal</option><option value="hybrid">Hybrid</option><option value="assumed-breach">Assumed breach</option><option value="physical">Physical</option></select></label>
        <label>Testing window note <input value={draft.testing_window} onChange={event => edit("testing_window", event.target.value)} required /></label>
      </div>
      <label>In scope targets <textarea value={joined(draft.in_scope)} onChange={event => edit("in_scope", lines(event.target.value))} placeholder="One domain, IP or CIDR per line" required /></label>
      <label>Excluded targets <textarea value={joined(draft.out_of_scope)} onChange={event => edit("out_of_scope", lines(event.target.value))} placeholder="One excluded target per line" /></label>
      <div className="roe-card-grid">
        <label>Window starts (device local time) <input type="datetime-local" value={windowStart} onChange={event => editWindow(event.target.value, windowEnd)} /></label>
        <label>Window ends (device local time) <input type="datetime-local" value={windowEnd} onChange={event => editWindow(windowStart, event.target.value)} /></label>
      </div>
      <p className="roe-card-windows">For repeated clock times at daylight saving fall-back, the earlier occurrence is used. Inspect the saved numeric offset before approval.</p>
      {draft.authorized_windows.length > 0 && <p className="roe-card-windows">Saved authorized windows (with offsets): {draft.authorized_windows.map(([start, end]) => `${start} → ${end}`).join(" · ")}. Enter both local times to replace them.</p>}
      <label>Prohibited actions <textarea value={joined(draft.prohibited_actions)} onChange={event => edit("prohibited_actions", lines(event.target.value))} placeholder="One action per line" /></label>
      <label>Permitted actions <textarea value={joined(draft.permitted_actions)} onChange={event => edit("permitted_actions", lines(event.target.value))} placeholder="One action per line" /></label>
      {error && <p className="roe-card-error" role="alert">{error}</p>}
      <button type="submit" disabled={busy}>{busy ? previewOnly ? "Preparing preview…" : "Validating…" : previewOnly ? "Preview candidate" : candidate ? "Revalidate candidate" : "Prepare review candidate"}</button>
    </fieldset></form>}
    {candidate && <section className="roe-candidate" aria-label="Exact candidate"><div><span>Candidate {candidate.version}</span><strong>{staleCandidate ? "Needs revalidation after newer chat" : previewOnly ? "Visual preview · no approval" : approvedCandidate ? "Scope approved" : approval === undefined ? "Approval status unavailable" : approval ? `Publication ${approval.publication_state.replace("_", " ")}` : "Awaiting explicit operator approval"}</strong></div>{candidate.source_turn_id && <p>Suggested from saved chat turn {candidate.source_turn_id} · {candidate.source_workflow_revision}. Check every field; the model cannot approve it.</p>}<p>SHA-256 of the {previewOnly ? "preview" : "exact reviewed"} document</p><code>{candidate.sha256}</code><details><summary>Inspect {previewOnly ? "preview" : "exact RoE"} JSON</summary><pre>{candidate.document_text}</pre></details><p className="roe-card-windows">{staleCandidate ? "A newer chat turn changed the review context. Prepare a new candidate before approval." : "Editing any field clears this displayed digest. No sandbox or agent run is started."}</p>{!previewOnly && !staleCandidate && (approval === null || (approval?.publication_state === "pending" && approval.candidate_id === candidate.id && approval.sha256 === candidate.sha256)) && !confirming && <button type="button" disabled={busy} onClick={() => setConfirming(true)}>{approval?.publication_state === "pending" ? "Retry publication…" : "Approve scope…"}</button>}{confirming && <div className="roe-approval-confirm" role="group" aria-label="Confirm scope approval"><strong>{approval?.publication_state === "pending" ? "Retry publishing this exact scope?" : "Approve this exact scope?"}</strong><p>Work {workId} · candidate {candidate.version}</p><code>{candidate.sha256}</code><p>Confirming publishes the reviewed RoE. It does not start a sandbox or run.</p><div><button type="button" disabled={busy} onClick={() => void confirmApproval()}>{approval?.publication_state === "pending" ? "Confirm publication retry" : "Confirm approval"}</button><button type="button" disabled={busy} onClick={() => setConfirming(false)}>Cancel</button></div></div>}</section>}
  </article>;
}
