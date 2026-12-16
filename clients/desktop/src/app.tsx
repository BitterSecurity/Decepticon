import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AgentAvatar } from "./agent-avatar";
import { coordinator } from "./avatars";
import { RoeCard } from "./roe-card";
import { WorkGlassUnderlay } from "./glass/underlay";
import { browserPreview, createWork, firstMessage, intakeStatus, latestTurn, listWorks, provisionWork, sendTurn, timeline, type FirstMessage, type IntakeTurn, type Work } from "./work-api";

type Draft = { text: string; sendId?: string };
const DRAFT_KEY = "decepticon-desktop-work-drafts-v1";
const SELECTED_KEY = "decepticon-desktop-selected-work-v1";
function readDrafts(): Record<string, Draft> {
  try {
    const raw = JSON.parse(localStorage.getItem(DRAFT_KEY) ?? "{}") as unknown;
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
    const drafts: Record<string, Draft> = {};
    for (const [key, value] of Object.entries(raw)) {
      if (!value || typeof value !== "object" || !("text" in value) || typeof value.text !== "string") continue;
      drafts[key] = { text: value.text, ...("sendId" in value && typeof value.sendId === "string" ? { sendId: value.sendId } : {}) };
    }
    return drafts;
  }
  catch { return {}; }
}
function message(cause: unknown) { return cause instanceof Error ? cause.message : String(cause); }
function stateLabel(work: Work) {
  return { provisioning: "Preparing local work", interviewing: "Ready for details", approval_pending: "Finishing scope approval", approved: "Scope approved", needs_attention: "Needs attention" }[work.state];
}

export function App() {
  const [works, setWorks] = useState<Work[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [first, setFirst] = useState<FirstMessage | null>(null);
  const [turns, setTurns] = useState<IntakeTurn[]>([]);
  const [modelReady, setModelReady] = useState<boolean | null>(null);
  const [pollError, setPollError] = useState("");
  const [pollRetry, setPollRetry] = useState(0);
  const [drafts, setDrafts] = useState<Record<string, Draft>>(readDrafts);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [error, setError] = useState("");
  const [panel, setPanel] = useState(false);
  const [rail, setRail] = useState(false);
  const transcript = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const composer = useRef<HTMLTextAreaElement>(null);
  const panelTrigger = useRef<HTMLButtonElement>(null);
  const panelClose = useRef<HTMLButtonElement>(null);
  const selection = useRef(0);
  const active = works.find(work => work.id === selected) ?? null;
  const draftKey = selected ?? "new";
  const draft = drafts[draftKey] ?? { text: "" };

  function updateDraft(value: Draft) {
    setDrafts(previous => {
      const next = { ...previous, [draftKey]: value };
      try { localStorage.setItem(DRAFT_KEY, JSON.stringify(next)); } catch { /* current window retains draft */ }
      return next;
    });
  }

  function selectWork(id: string | null) {
    if (id === selected) return;
    selection.current += 1;
    setSelected(id);
  }

  useEffect(() => {
    let alive = true;
    void listWorks().then(items => {
      if (!alive) return;
      setWorks(items);
      let remembered: string | null = null;
      try { remembered = localStorage.getItem(SELECTED_KEY); } catch { /* use first work */ }
      selectWork(remembered && items.some(item => item.id === remembered) ? remembered : items[0]?.id ?? null);
      setLoading(false);
      setLoadFailed(false);
    }).catch(cause => { if (alive) { setError(message(cause)); setLoading(false); setLoadFailed(true); } });
    return () => { alive = false; };
  }, [loadAttempt]);

  useEffect(() => {
    if (loading) return;
    try {
      if (selected) localStorage.setItem(SELECTED_KEY, selected);
      else localStorage.removeItem(SELECTED_KEY);
    } catch { /* selection remains in this window */ }
  }, [selected, loading]);

  useEffect(() => {
    const generation = selection.current;
    pinned.current = true;
    setFirst(null);
    setTurns([]);
    if (!selected) { requestAnimationFrame(() => composer.current?.focus()); return; }
    void Promise.all([firstMessage(selected), timeline(selected)]).then(([entry, history]) => {
      if (selection.current !== generation) return;
      setFirst(entry);
      setTurns(history);
    }).catch(cause => { if (selection.current === generation) setError(message(cause)); });
  }, [selected]);

  useEffect(() => {
    let alive = true;
    setModelReady(null);
    setPollError("");
    if (!selected) return () => { alive = false; };
    void intakeStatus().then(status => {
      if (alive) setModelReady(status.configured);
    }).catch(cause => {
      if (alive) setPollError(`Cannot check the local model: ${message(cause)}`);
    });
    return () => { alive = false; };
  }, [selected, pollRetry]);

  const lastTurn = turns.at(-1);
  const firstTurn = turns.find(turn => turn.request_id === first?.request_id);
  const unresolvedTurn = turns.find(turn => ["pending", "running"].includes(turn.state));
  const failedTurn = turns.find(turn => ["uncertain", "blocked"].includes(turn.state));
  useEffect(() => {
    if (!selected || !modelReady || pollError || failedTurn || !unresolvedTurn) return;
    let alive = true;
    const workId = selected;
    const sequence = unresolvedTurn.sequence;
    const generation = selection.current;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const current = await latestTurn(workId, sequence);
        if (!alive || selection.current !== generation) return;
        if (!current) throw new Error("Saved intake turn is unavailable.");
        setTurns(previous => previous.map(turn => turn.sequence === sequence ? current : turn));
        if (["pending", "running"].includes(current.state)) {
          timer = setTimeout(() => { void poll(); }, 1200);
        } else {
          const history = await timeline(workId);
          if (alive && selection.current === generation) setTurns(previous => {
            const bySequence = new Map(previous.map(turn => [turn.sequence, turn]));
            for (const saved of history) {
              const currentTurn = bySequence.get(saved.sequence);
              const rank = (state: string) => state === "pending" ? 0 : state === "running" ? 1 : 2;
              if (!currentTurn || rank(saved.state) >= rank(currentTurn.state)) bySequence.set(saved.sequence, saved);
            }
            return [...bySequence.values()].sort((a, b) => a.sequence - b.sequence);
          });
        }
      } catch (cause) {
        if (alive && selection.current === generation) setPollError(`Cannot refresh the saved reply: ${message(cause)}`);
      }
    };
    timer = setTimeout(() => { void poll(); }, 1200);
    return () => { alive = false; if (timer) clearTimeout(timer); };
  }, [selected, modelReady, pollError, failedTurn?.sequence, unresolvedTurn?.sequence, unresolvedTurn?.state, pollRetry]);

  useLayoutEffect(() => {
    const view = transcript.current, body = content.current, bottom = dock.current;
    if (!view || !body || !bottom) return;
    const update = () => {
      view.style.setProperty("--dock-height", `${bottom.offsetHeight}px`);
      if (pinned.current) view.scrollTop = view.scrollHeight;
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(body);
    observer.observe(bottom);
    return () => observer.disconnect();
  }, [selected]);

  useEffect(() => {
    if (!panel) return;
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") closePanel(); };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [panel]);
  function closePanel() { setPanel(false); requestAnimationFrame(() => panelTrigger.current?.focus()); }
  function openPanel() { setPanel(true); requestAnimationFrame(() => panelClose.current?.focus()); }

  async function send() {
    const text = draft.text.trim();
    if (!text || busy || loading) return;
    const requestId = draft.sendId ?? crypto.randomUUID();
    const sourceKey = draftKey;
    const sourceText = draft.text;
    const sourceSelection = selection.current;
    const stillViewingSource = () => selection.current === sourceSelection;
    updateDraft({ text: draft.text, sendId: requestId });
    setBusy(true);
    setError("");
    try {
      if (selected) {
        if (active?.state === "provisioning") {
          await provisionWork(selected);
          setWorks(await listWorks());
        }
        await sendTurn(selected, requestId, text);
        const history = await timeline(selected);
        if (stillViewingSource()) setTurns(history);
      } else {
        const work = await createWork(requestId, text);
        await provisionWork(work.id);
        setWorks(await listWorks());
        if (stillViewingSource()) selectWork(work.id);
      }
      setDrafts(previous => {
        if (previous[sourceKey]?.sendId !== requestId || previous[sourceKey]?.text !== sourceText) return previous;
        const next = { ...previous, [sourceKey]: { text: "" } };
        try { localStorage.setItem(DRAFT_KEY, JSON.stringify(next)); } catch { /* current window retains draft */ }
        return next;
      });
    } catch (cause) {
      if (stillViewingSource()) setError(message(cause));
    } finally {
      setBusy(false);
      if (stillViewingSource()) requestAnimationFrame(() => composer.current?.focus());
    }
  }

  return <div className="desktop-frame">
    <header className="window-strip" aria-label="Workspace navigation"><div className="toolbar-glass"><WorkGlassUnderlay /><button type="button" aria-label={rail ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={rail} onClick={() => setRail(!rail)}>☰</button><span>DECEPTICON</span><span className="toolbar-location">Local work</span></div></header>
    <aside className="desktop-rail" data-expanded={rail} aria-label="Work navigation">
      <button className="mark" aria-label="New Decepticon work" title="New work" onClick={() => { selectWork(null); setError(""); }}><span className="brand-mark">D</span>{rail && <strong>Decepticon</strong>}</button>
      <button className="rail-action" title="New work" onClick={() => { selectWork(null); setError(""); }}><span>＋</span>{rail && "New work"}</button>
      <div className="rail-rule" />
      {works.map(work => <button key={work.id} className="rail-work" aria-current={selected === work.id || undefined} title={work.title} onClick={() => { selectWork(work.id); setError(""); }}><span className="rail-dot" />{rail && <span>{work.title}</span>}</button>)}
      <span className="rail-foot">{rail ? "Local only" : "◐"}</span>
    </aside>
    <main className="workspace-surface" data-panel={panel}>
      <WorkGlassUnderlay />
      <section className="conversation" aria-label="Decepticon work conversation">
        <header className="conversation-header"><div className="conversation-title"><span className="eyebrow">WORKSPACE</span><h1>{active?.title ?? "New work"}</h1></div><div className="companion-identity"><AgentAvatar definition={coordinator} color="#b84150" size={130} label="Decepticon" still /><span className="presence"><span className="presence-dot" />Local workspace</span>{!active && <div className="welcome-hero"><h2>What would you like to assess?</h2><p>Tell Decepticon about an authorized engagement. Your first message creates a local work.</p></div>}</div><button ref={panelTrigger} className="text-button" onClick={() => panel ? closePanel() : openPanel()} aria-label={panel ? "Hide work details" : "Show work details"} aria-expanded={panel}>{panel ? "Hide details" : "Work details"}</button></header>
        <div ref={transcript} className="transcript" role="log" tabIndex={0} aria-live="polite" onScroll={event => { const node = event.currentTarget; pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 8; }}>
          <div ref={content} className="transcript-content">
            {browserPreview && <div className="preview-notice">Browser preview. Works here stay in this tab and are not sent to the native service.</div>}
            {first && <div className="bubble-row user"><span className="speaker">You</span><div className="bubble">{first.content}</div>{firstTurn?.assistant_content && <div className="bubble-row assistant"><span className="speaker">Decepticon</span><div className="bubble">{firstTurn.assistant_content}</div></div>}</div>}
            {turns.filter(turn => turn.request_id !== first?.request_id).map(turn => <div key={turn.id} className="bubble-row user"><span className="speaker">You</span><div className="bubble">{turn.user_content}</div>{turn.assistant_content && <div className="bubble-row assistant"><span className="speaker">Decepticon</span><div className="bubble">{turn.assistant_content}</div></div>}</div>)}
            {active && <div className="pending-note"><span className="pending-dot" />{browserPreview ? "Messages saved in this browser preview. AI replies require the native app." : pollError ? <>{pollError} <button type="button" onClick={() => { setPollError(""); setPollRetry(value => value + 1); }}>Retry</button></> : modelReady === false ? <>Messages saved. Set up a model to continue the AI interview. <button type="button" onClick={() => setPollRetry(value => value + 1)}>Check again</button></> : failedTurn ? "Intake needs review before continuing." : lastTurn && ["pending", "running"].includes(lastTurn.state) ? "Decepticon is considering your request…" : "Messages saved in this work."}</div>}
            {active && (active.state === "interviewing" || active.state === "approval_pending" || active.state === "approved") && <RoeCard workId={active.id} turns={turns} onExpand={() => { pinned.current = false; }} onApproved={() => setWorks(previous => previous.map(work => work.id === active.id ? { ...work, state: "approved" } : work))} />}
          </div>
        </div>
        <div ref={dock} className="composer-dock"><form className="composer" onSubmit={event => { event.preventDefault(); void send(); }}><WorkGlassUnderlay /><textarea ref={composer} aria-label="Message Decepticon" placeholder="Describe your authorized work…" rows={2} value={draft.text} onChange={event => updateDraft({ text: event.target.value })} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); event.currentTarget.form?.requestSubmit(); } }} /><div className="composer-bottom"><span>Local work</span><button type="submit" aria-label="Send message" disabled={!draft.text.trim() || busy || loading || loadFailed}>↑</button></div></form>{error && <p role="alert" className="error">{error}{loadFailed && <button type="button" onClick={() => { setLoading(true); setError(""); setLoadAttempt(value => value + 1); }}>Retry loading works</button>}</p>}</div>
      </section>
      {panel && <aside className="detail-panel" aria-label="Work details"><div className="detail-header"><strong>Work details</strong><button ref={panelClose} onClick={closePanel} aria-label="Close work details">×</button></div><div className="detail-section"><span className="eyebrow">CURRENT WORK</span><h2>{active?.title ?? "Start a conversation"}</h2><p>{active ? "Your messages are saved on this device. AI intake and scope approval will appear when their runtime is connected." : "A first message creates a private work on this device."}</p></div>{active && <div className="detail-section"><span className="eyebrow">STATUS</span><p>{stateLabel(active)}</p><p>Run and findings are unavailable until an approved scope and isolated sandbox exist.</p></div>}</aside>}
    </main>
  </div>;
}
