import { useEffect, useState } from "react";
import { approveRoe, browserPreview, latestRoe, proposeRoe, roeReceipt, type IntakeTurn, type RoePreview, type RoeReceipt, type ScopeDraft } from "./work-api";

const lines = (value: string) => value.split(/\r?\n/).map(item => item.trim()).filter(Boolean);
const notice = (cause: unknown) => cause instanceof Error ? cause.message : String(cause);
const emptyDraft = () => ({ client: "", authorization: "", start: "", end: "", windowStart: "", windowEnd: "", kind: "external", targets: "", excluded: "", permitted: "", prohibited: "" });

export function RoeCard({ workId, turns, onApproved }: { workId: string; turns: IntakeTurn[]; onApproved: () => void }) {
  const [draft, setDraft] = useState(emptyDraft);
  const [candidate, setCandidate] = useState<RoePreview | null>(null);
  const [receipt, setReceipt] = useState<RoeReceipt | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const lastSequence = turns.at(-1)?.sequence ?? 0;
  useEffect(() => {
    let alive = true;
    setCandidate(null); setReceipt(null); setError("");
    void Promise.all([latestRoe(workId), roeReceipt(workId)]).then(([next, approved]) => {
      if (alive) { setCandidate(next); setReceipt(approved); }
    }).catch(cause => { if (alive) setError(notice(cause)); });
    return () => { alive = false; };
  }, [workId, lastSequence]);
  useEffect(() => { setDraft(emptyDraft()); }, [workId]);
  function set(field: keyof typeof draft, value: string) { setDraft(previous => ({ ...previous, [field]: value })); setCandidate(null); }
  async function save() {
    setBusy(true); setError("");
    try {
      const start = new Date(draft.windowStart).toISOString();
      const end = new Date(draft.windowEnd).toISOString();
      const scope: ScopeDraft = {
        client: draft.client.trim(), authorization_reference: draft.authorization.trim(), start_date: draft.start,
        end_date: draft.end, testing_window: `${start} to ${end}`, engagement_type: draft.kind.trim(),
        in_scope: lines(draft.targets), out_of_scope: lines(draft.excluded), authorized_windows: [[start, end]],
        permitted_actions: lines(draft.permitted), prohibited_actions: lines(draft.prohibited),
      };
      setCandidate(await proposeRoe(workId, scope));
    } catch (cause) { setError(notice(cause)); }
    finally { setBusy(false); }
  }
  async function approve() {
    if (!candidate) return;
    setBusy(true); setError("");
    try {
      const approved = await approveRoe(workId, candidate.id, candidate.sha256);
      if (approved) { setReceipt(approved); onApproved(); }
    } catch (cause) {
      setError(notice(cause));
      setCandidate(await latestRoe(workId).catch(() => null));
    } finally { setBusy(false); }
  }
  if (receipt?.publication_state === "approved") return <section className="roe-card" aria-label="Approved rules of engagement"><span className="eyebrow">SCOPE APPROVED</span><p>RoE saved for this work. Execution will be available after sandbox admission is connected.</p><code>{receipt.sha256}</code></section>;
  return <section className="roe-card" aria-label="Rules of engagement">
    <span className="eyebrow">RULES OF ENGAGEMENT</span>
    <h2>Review the scope together</h2>
    <p>Use the conversation for context. Enter the authorized scope yourself before approval.</p>
    {browserPreview && <p className="roe-preview-warning">Browser preview. Saving and approval require the native app.</p>}
    <div className="roe-form-grid">
      <label>Client<input value={draft.client} onChange={event => set("client", event.target.value)} /></label>
      <label>Authorization reference<input value={draft.authorization} onChange={event => set("authorization", event.target.value)} /></label>
      <label>Start date<input type="date" value={draft.start} onChange={event => set("start", event.target.value)} /></label>
      <label>End date<input type="date" value={draft.end} onChange={event => set("end", event.target.value)} /></label>
      <label>Window begins<input type="datetime-local" value={draft.windowStart} onChange={event => set("windowStart", event.target.value)} /></label>
      <label>Window ends<input type="datetime-local" value={draft.windowEnd} onChange={event => set("windowEnd", event.target.value)} /></label>
      <label>Engagement type<input value={draft.kind} onChange={event => set("kind", event.target.value)} /></label>
      <label>In scope, one target per line<textarea value={draft.targets} onChange={event => set("targets", event.target.value)} /></label>
      <label>Out of scope<textarea value={draft.excluded} onChange={event => set("excluded", event.target.value)} /></label>
      <label>Permitted actions<textarea value={draft.permitted} onChange={event => set("permitted", event.target.value)} /></label>
      <label>Prohibited actions<textarea value={draft.prohibited} onChange={event => set("prohibited", event.target.value)} /></label>
    </div>
    <button type="button" className="roe-action" onClick={() => void save()} disabled={busy || browserPreview || !draft.client.trim() || !draft.authorization.trim() || !draft.targets.trim() || !draft.windowStart || !draft.windowEnd || !draft.start || !draft.end}>Save scope for review</button>
    {candidate && <div className="roe-candidate"><span className="eyebrow">CANDIDATE {candidate.version}</span><p>Review the saved scope and confirm its full digest in the native dialog.</p><pre>{JSON.stringify(candidate.document, null, 2)}</pre><code>{candidate.sha256}</code><button type="button" className="roe-action" onClick={() => void approve()} disabled={busy || browserPreview || candidate.context_turn_sequence !== lastSequence}>Approve in native dialog</button>{candidate.context_turn_sequence !== lastSequence && <p>Conversation changed. Save a new scope before approval.</p>}</div>}
    {error && <p role="alert" className="error">{error}</p>}
  </section>;
}
