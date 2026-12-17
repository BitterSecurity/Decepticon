import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AgentAvatar } from "./agent-avatar";
import { coordinator } from "./avatars";
import { RoeCard } from "./roe-card";
import { ModelSettings } from "./model-settings";
import { WorkGlassUnderlay } from "./glass/underlay";
import { browserPreview, createWork, firstMessage, listWorks, provisionWork, sendTurn, timeline, type FirstMessage, type IntakeTurn, type Work } from "./work-api";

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
  const [drafts, setDrafts] = useState<Record<string, Draft>>(readDrafts);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [timelineAttempt, setTimelineAttempt] = useState(0);
  const [timelineLoadedFor, setTimelineLoadedFor] = useState<string | null>(null);
  const [timelineFailedFor, setTimelineFailedFor] = useState<string | null>(null);
  const [error, setError] = useState("");
  const [panel, setPanel] = useState(false);
  const [rail, setRail] = useState(false);
  const [modelSettings, setModelSettings] = useState(false);
  const transcript = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const pinned = useRef(true);
  const composer = useRef<HTMLTextAreaElement>(null);
  const panelTrigger = useRef<HTMLButtonElement>(null);
  const panelClose = useRef<HTMLButtonElement>(null);
  const modelTrigger = useRef<HTMLButtonElement>(null);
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
    setTimelineLoadedFor(null);
    setTimelineFailedFor(null);
    setFirst(null);
    setTurns([]);
    if (!selected) { requestAnimationFrame(() => composer.current?.focus()); return; }
    void Promise.all([firstMessage(selected), timeline(selected)]).then(([entry, history]) => {
      if (selection.current !== generation) return;
      setFirst(entry);
      setTurns(history);
      setTimelineLoadedFor(selected);
    }).catch(cause => { if (selection.current === generation) { setError(message(cause)); setTimelineFailedFor(selected); } });
  }, [selected, timelineAttempt]);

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

  async function refreshSelectedTimeline(id: string): Promise<IntakeTurn[]> {
    const generation = selection.current;
    const history = await timeline(id);
    if (generation !== selection.current || selected !== id) throw new Error("Work changed while refreshing the conversation.");
    setTurns(history);
    return history;
  }

  return <div className="desktop-frame">
    <header className="window-strip" aria-label="Workspace navigation"><div className="toolbar-glass"><WorkGlassUnderlay /><button type="button" aria-label={rail ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={rail} onClick={() => setRail(!rail)}>☰</button><span>DECEPTICON</span><span className="toolbar-location">Local work</span></div></header>
    <aside className="desktop-rail" data-expanded={rail} aria-label="Work navigation">
      <button className="mark" aria-label="New Decepticon work" title="New work" onClick={() => { selectWork(null); setError(""); }}><span className="brand-mark">D</span>{rail && <strong>Decepticon</strong>}</button>
      <button className="rail-action" title="New work" onClick={() => { selectWork(null); setError(""); }}><span>＋</span>{rail && "New work"}</button>
      <div className="rail-rule" />
      {works.map(work => <button key={work.id} className="rail-work" aria-current={selected === work.id || undefined} title={work.title} onClick={() => { selectWork(work.id); setError(""); }}><span className="rail-dot" />{rail && <span>{work.title}</span>}</button>)}
      <button ref={modelTrigger} type="button" className="rail-action" title="Model settings" aria-label="Model settings" onClick={() => setModelSettings(true)}><span>⚙</span>{rail && "Model"}</button>
      <span className="rail-foot">{rail ? "Local only" : "◐"}</span>
    </aside>
    <main className="workspace-surface" data-panel={panel}>
      <WorkGlassUnderlay />
      <section className="conversation" aria-label="Decepticon work conversation">
        <header className="conversation-header"><div className="conversation-title"><span className="eyebrow">WORKSPACE</span><h1>{active?.title ?? "New work"}</h1></div><div className="companion-identity"><AgentAvatar definition={coordinator} color="#b84150" size={130} label="Decepticon" still /><span className="presence"><span className="presence-dot" />Local workspace</span>{!active && <div className="welcome-hero"><h2>What would you like to assess?</h2><p>Tell Decepticon about an authorized engagement. Your first message creates a local work.</p></div>}</div><button ref={panelTrigger} className="text-button" onClick={() => panel ? closePanel() : openPanel()} aria-label={panel ? "Hide work details" : "Show work details"} aria-expanded={panel}>{panel ? "Hide details" : "Work details"}</button></header>
        <div ref={transcript} className="transcript" role="log" tabIndex={0} aria-live="polite" onScroll={event => { const node = event.currentTarget; pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 8; }}>
          <div ref={content} className="transcript-content">
            {browserPreview && <div className="preview-notice">Browser preview. Works here stay in this tab and are not sent to the native service.</div>}
            {first && <div className="bubble-row user"><span className="speaker">You</span><div className="bubble">{first.content}</div></div>}
            {turns.filter(turn => turn.request_id !== first?.request_id).map(turn => <div key={turn.id} className="bubble-row user"><span className="speaker">You</span><div className="bubble">{turn.user_content}</div>{turn.assistant_content && <div className="bubble-row assistant"><span className="speaker">Decepticon</span><div className="bubble">{turn.assistant_content}</div></div>}</div>)}
            {active && <div className="pending-note"><span className="pending-dot" />{turns.at(-1)?.state === "uncertain" ? "Intake needs review before continuing." : "Messages saved. AI intake is not connected in this build."}</div>}
            {active && timelineFailedFor === active.id && <button type="button" className="roe-action" onClick={() => { setError(""); setTimelineAttempt(value => value + 1); }}>Retry conversation</button>}
            {active && timelineLoadedFor === active.id && (active.state === "interviewing" || active.state === "approval_pending" || active.state === "approved") && <RoeCard workId={active.id} turns={turns} onRefreshTimeline={() => refreshSelectedTimeline(active.id)} onExpand={() => { pinned.current = false; }} onApproved={() => setWorks(previous => previous.map(work => work.id === active.id ? { ...work, state: "approved" } : work))} />}
          </div>
        </div>
        <div ref={dock} className="composer-dock"><form className="composer" onSubmit={event => { event.preventDefault(); void send(); }}><WorkGlassUnderlay /><textarea ref={composer} aria-label="Message Decepticon" placeholder="Describe your authorized work…" rows={2} value={draft.text} onChange={event => updateDraft({ text: event.target.value })} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); event.currentTarget.form?.requestSubmit(); } }} /><div className="composer-bottom"><span>Local work</span><button type="submit" aria-label="Send message" disabled={!draft.text.trim() || busy || loading || loadFailed}>↑</button></div></form>{error && <p role="alert" className="error">{error}{loadFailed && <button type="button" onClick={() => { setLoading(true); setError(""); setLoadAttempt(value => value + 1); }}>Retry loading works</button>}</p>}</div>
      </section>
      {panel && <aside className="detail-panel" aria-label="Work details"><div className="detail-header"><strong>Work details</strong><button ref={panelClose} onClick={closePanel} aria-label="Close work details">×</button></div><div className="detail-section"><span className="eyebrow">CURRENT WORK</span><h2>{active?.title ?? "Start a conversation"}</h2><p>{active ? "Your messages are saved on this device. AI intake and scope approval will appear when their runtime is connected." : "A first message creates a private work on this device."}</p></div>{active && <div className="detail-section"><span className="eyebrow">STATUS</span><p>{stateLabel(active)}</p><p>Run and findings are unavailable until an approved scope and isolated sandbox exist.</p></div>}</aside>}
    </main>
    {modelSettings && <ModelSettings onClose={() => { setModelSettings(false); requestAnimationFrame(() => modelTrigger.current?.focus()); }} />}
  </div>;
}
