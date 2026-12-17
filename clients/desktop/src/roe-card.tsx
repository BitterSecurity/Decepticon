import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { approveRoe, browserPreview, latestRoe, openRoe, proposeRoe, roeReceipt, type IntakeTurn, type RoePreview, type RoeReceipt, type RoeReview, type ScopeDraft } from "./work-api";

const lines = (value: string) => value.split(/\r?\n/).map(item => item.trim()).filter(Boolean);
const notice = (cause: unknown) => cause instanceof Error ? cause.message : String(cause);
const emptyDraft = () => ({ client: "", authorization: "", start: "", end: "", windowStart: "", windowEnd: "", kind: "external", targets: "", excluded: "", permitted: "", prohibited: "" });
const matchesReview = (review: RoeReview | null, displayed: IntakeTurn | undefined) =>
  !!review?.ready && !!displayed && displayed.state === "completed" && displayed.id === review.turn_id && displayed.sequence === review.turn_sequence;

export function RoeCard({ workId, turns, onRefreshTimeline, onApproved, onExpand }: { workId: string; turns: IntakeTurn[]; onRefreshTimeline: () => Promise<IntakeTurn[]>; onApproved: () => void; onExpand: () => void }) {
  const [draft, setDraft] = useState(emptyDraft);
  const [candidate, setCandidate] = useState<RoePreview | null>(null);
  const [receipt, setReceipt] = useState<RoeReceipt | null>(null);
  const [review, setReview] = useState<RoeReview | null>(null);
  const [stale, setStale] = useState(false);
  const [contextVisible, setContextVisible] = useState(true);
  const [busy, setBusy] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [error, setError] = useState("");
  const revision = useRef(0);
  const currentWork = useRef(workId);
  const card = useRef<HTMLElement>(null);
  const lastSequence = turns.at(-1)?.sequence ?? 0;
  const displayedTurn = turns.at(-1);
  const displayedMatchesReview = matchesReview(review, displayedTurn);
  useLayoutEffect(() => {
    if (!expanded) return;
    const scroll = card.current?.closest<HTMLElement>(".transcript");
    if (!scroll || !card.current) return;
    scroll.scrollTop += card.current.getBoundingClientRect().top - scroll.getBoundingClientRect().top - 12;
  }, [expanded]);
  useEffect(() => {
    let alive = true;
    const current = ++revision.current;
    if (currentWork.current !== workId) {
      currentWork.current = workId;
      setDraft(emptyDraft()); setExpanded(false); setBusy(false); setStale(false); setReview(null); setContextVisible(true);
    }
    setCandidate(null); setReceipt(null); setError(""); setBusy(false);
    void Promise.all([openRoe(workId, displayedTurn), roeReceipt(workId)]).then(([context, approved]) => {
      if (alive) { setReview(context); if (revision.current === current) setCandidate(context.candidate); setReceipt(approved); }
    }).catch(cause => { if (alive && revision.current === current) { setError(notice(cause)); setStale(true); setContextVisible(false); void onRefreshTimeline().then(() => { if (alive) setContextVisible(true); }).catch(() => {}); } });
    return () => { alive = false; };
  }, [workId]);
  useEffect(() => {
    if (review && (lastSequence > (review.turn_sequence ?? 0) || (!review.ready && displayedTurn?.state === "completed"))) setStale(true);
  }, [lastSequence, displayedTurn?.state, review]);
  async function refreshReview() {
    const current = revision.current;
    setBusy(true); setError("");
    try {
      if (!contextVisible || displayedTurn?.state !== "completed") {
        await onRefreshTimeline();
        if (revision.current === current) setContextVisible(true);
        return;
      }
      const next = await openRoe(workId, displayedTurn);
      const displayed = turns.at(-1);
      if (next.ready && (!displayed || displayed.id !== next.turn_id || displayed.sequence !== next.turn_sequence)) {
        await onRefreshTimeline();
        if (revision.current === current) setError("Conversation changed again. Review the new turn before saving.");
        return;
      }
      if (revision.current === current) { setReview(next); setCandidate(next.candidate); setStale(!next.ready); }
    } catch (cause) { if (revision.current === current) { setError(notice(cause)); setStale(true); setContextVisible(false); } }
    finally { if (revision.current === current) setBusy(false); }
  }
  function set(field: keyof typeof draft, value: string) { ++revision.current; setDraft(previous => ({ ...previous, [field]: value })); setCandidate(null); }
  async function save() {
    const current = revision.current;
    if (!displayedMatchesReview) return;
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
      const next = await proposeRoe(workId, scope);
      if (revision.current === current) setCandidate(next);
    } catch (cause) {
      if (revision.current === current) {
        const message = notice(cause);
        setError(message);
        if (message.startsWith("RoE context changed.")) {
          setStale(true); setCandidate(null); setReview(null); setContextVisible(false);
          try { await onRefreshTimeline(); if (revision.current === current) setContextVisible(true); }
          catch (refreshError) { if (revision.current === current) setError(`${message} ${notice(refreshError)}`); }
        }
      }
    }
    finally { if (revision.current === current) setBusy(false); }
  }
  async function approve() {
    if (!candidate || !displayedMatchesReview) return;
    const current = revision.current;
    setBusy(true); setError("");
    try {
      const approved = await approveRoe(workId, candidate.id, candidate.sha256);
      if (approved && revision.current === current) { setReceipt(approved); onApproved(); }
    } catch (cause) {
      if (revision.current === current) {
        setError(notice(cause));
        const next = await latestRoe(workId).catch(() => null);
        if (revision.current === current) setCandidate(next);
      }
    } finally { if (revision.current === current) setBusy(false); }
  }
  if (receipt?.publication_state === "approved") return <section className="roe-card" aria-label="Approved rules of engagement"><span className="eyebrow">SCOPE APPROVED</span><p>RoE saved for this work. Execution will be available after sandbox admission is connected.</p><code>{receipt.sha256}</code></section>;
  return <section ref={card} className="roe-card" aria-label="Rules of engagement">
    <div className="roe-card-head"><div><span className="eyebrow">RULES OF ENGAGEMENT</span><h2>{candidate ? "Scope ready for review" : "Set your authorized scope"}</h2></div><button type="button" className="roe-toggle" aria-expanded={expanded} onClick={() => { if (!expanded) onExpand(); setExpanded(value => !value); }}>{expanded ? "Hide" : "Review scope"}</button></div>
    {expanded && <p>Use the conversation for context. Enter the authorized scope yourself before approval.</p>}
    {browserPreview && <p className="roe-preview-warning">Browser preview. Saving and approval require the native app.</p>}
    {stale && <p role="alert" className="roe-preview-warning">Conversation or scope changed. Your entries are kept. Review the updated context before saving.</p>}
    {expanded && stale && <section className="roe-context-review" aria-label="Latest conversation turn for scope review">
      <h3>Latest conversation turn</h3>
      {displayedTurn ? <div className="roe-context-transcript" tabIndex={0}>
        <strong>You</strong><p>{displayedTurn.user_content}</p>
        <strong>Decepticon</strong><p>{displayedTurn.assistant_content ?? "Response pending."}</p>
      </div> : <p>Refresh the conversation to see the latest turn.</p>}
    </section>}
    {expanded && stale && <button type="button" className="roe-action" onClick={() => void refreshReview()} disabled={busy || browserPreview}>{contextVisible && displayedTurn?.state === "completed" ? "Use reviewed context" : "Refresh conversation"}</button>}
    {expanded && !stale && review && !review.ready && !browserPreview && <p className="roe-preview-warning">Wait for the conversation to finish before saving scope.</p>}
    {expanded && <fieldset className="roe-form-grid" disabled={busy}>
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
    </fieldset>}
    {expanded && <button type="button" className="roe-action" onClick={() => void save()} disabled={busy || stale || !displayedMatchesReview || browserPreview || !draft.client.trim() || !draft.authorization.trim() || !draft.targets.trim() || !draft.windowStart || !draft.windowEnd || !draft.start || !draft.end}>Save scope for review</button>}
    {expanded && candidate && <div className="roe-candidate"><span className="eyebrow">CANDIDATE {candidate.version}</span><p>Review the saved scope and confirm its full digest in the native dialog.</p><pre>{JSON.stringify(candidate.document, null, 2)}</pre><code>{candidate.sha256}</code><button type="button" className="roe-action" onClick={() => void approve()} disabled={busy || stale || !displayedMatchesReview || browserPreview || candidate.context_turn_sequence !== lastSequence}>Approve in native dialog</button>{candidate.context_turn_sequence !== lastSequence && <p>Conversation changed. Save a new scope before approval.</p>}</div>}
    {error && <p role="alert" className="error">{error}</p>}
  </section>;
}
