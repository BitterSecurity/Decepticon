import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AgentAvatar } from "./agent-avatar";
import { coordinator } from "./avatars";
import { WorkGlassUnderlay } from "./glass/underlay";
import { nativeWindows, WindowCaption } from "./window-caption";
import { browserPreview, createWork, firstMessage, intakeStatus, intakeTurn, listWorks, provisionWork, sendTurn, timeline, type FirstMessage, type IntakeStatus, type IntakeTurn, type Work } from "./work-api";

type Draft = { text: string; sendId?: string };
type Atmosphere = "day" | "night";
const ATMOSPHERE_KEY = "decepticon-desktop-atmosphere-v1";
function readAtmosphere(): Atmosphere {
  const fallback = window.matchMedia("(prefers-color-scheme: dark)").matches ? "night" : "day";
  try {
    const saved = localStorage.getItem(ATMOSPHERE_KEY);
    if (saved === "day" || saved === "night") return saved;
  } catch { return fallback; }
  return fallback;
}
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
  return { provisioning: "Preparing engagement", interviewing: "Scope pending", needs_attention: "Needs attention" }[work.state];
}
function mergeTurns(previous: IntakeTurn[], incoming: IntakeTurn[]): IntakeTurn[] {
  const bySequence = new Map(previous.map(turn => [turn.sequence, turn]));
  for (const turn of incoming) {
    const saved = bySequence.get(turn.sequence);
    const rank = (state: string) => state === "pending" ? 0 : state === "running" ? 1 : 2;
    if (saved && rank(turn.state) < rank(saved.state)) continue;
    bySequence.set(turn.sequence, turn);
  }
  return [...bySequence.values()].sort((a, b) => a.sequence - b.sequence);
}

export function App() {
  const [works, setWorks] = useState<Work[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [first, setFirst] = useState<FirstMessage | null>(null);
  const [turns, setTurns] = useState<IntakeTurn[]>([]);
  const [status, setStatus] = useState<IntakeStatus | null>(null);
  const [observationError, setObservationError] = useState("");
  const [refreshAttempt, setRefreshAttempt] = useState(0);
  const [drafts, setDrafts] = useState<Record<string, Draft>>(readDrafts);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [error, setError] = useState("");
  const [panel, setPanel] = useState(false);
  const [rail, setRail] = useState(true);
  const [atmosphere, setAtmosphere] = useState<Atmosphere>(readAtmosphere);
  function chooseAtmosphere(value: Atmosphere) {
    setAtmosphere(value);
    try { localStorage.setItem(ATMOSPHERE_KEY, value); } catch { return; }
  }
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
    pinned.current = true;
    setFirst(null);
    setTurns([]);
    setStatus(null);
    setObservationError("");
  }, [selected]);

  useEffect(() => {
    const generation = selection.current;
    let cancelled = false;
    const current = () => !cancelled && selection.current === generation;
    if (!selected) { requestAnimationFrame(() => composer.current?.focus()); return; }
    void Promise.all([firstMessage(selected), timeline(selected)]).then(([entry, history]) => {
      if (!current()) return;
      setFirst(entry);
      setTurns(previous => mergeTurns(previous.filter(turn => turn.work_id === selected), history));
    }).catch(cause => { if (current()) setObservationError(message(cause)); });
    void intakeStatus().then(readiness => {
      if (current()) setStatus(readiness);
    }).catch(cause => { if (current()) setObservationError(message(cause)); });
    return () => { cancelled = true; };
  }, [selected, refreshAttempt]);

  useEffect(() => {
    if (!selected || !first || observationError || status?.configured !== true) return;
    const unresolved = turns.filter(turn => turn.state === "pending" || turn.state === "running");
    if (!unresolved.length) return;
    const generation = selection.current;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const updates = await Promise.all(unresolved.map(turn => intakeTurn(selected, turn.sequence)));
        if (cancelled || selection.current !== generation) return;
        setTurns(previous => mergeTurns(previous, updates.filter((turn): turn is IntakeTurn => turn !== null)));
        setObservationError("");
      } catch (cause) {
        if (!cancelled && selection.current === generation) setObservationError(message(cause));
      }
      if (!cancelled) timer = setTimeout(refresh, 1500);
    };
    timer = setTimeout(refresh, 1500);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [selected, first, turns, status?.configured, observationError, refreshAttempt]);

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

  useLayoutEffect(() => {
    const input = composer.current;
    if (!input) return;
    const resize = () => {
      input.style.height = "0px";
      input.style.height = `${Math.min(180, Math.max(72, input.scrollHeight))}px`;
    };
    resize();
    let width = input.clientWidth;
    let frame = 0;
    const observer = new ResizeObserver(() => {
      const next = input.clientWidth;
      if (next === width) return;
      width = next;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(resize);
    });
    observer.observe(input);
    return () => { cancelAnimationFrame(frame); observer.disconnect(); };
  }, [draft.text, selected]);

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
        if (stillViewingSource()) setTurns(previous => mergeTurns(previous, history));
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

  return <div className="desktop-frame" data-atmosphere={atmosphere}>
    <header className="window-strip" aria-label="Workspace navigation"><div className="toolbar-glass"><WorkGlassUnderlay /><button type="button" aria-label={rail ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={rail} onClick={() => setRail(!rail)}>☰</button><span>DECEPTICON</span><span className="toolbar-location">Engagements</span></div>{nativeWindows && <><div className="window-drag" data-tauri-drag-region aria-hidden="true" /><WindowCaption onError={setError} /></>}</header>
    <aside className="desktop-rail" data-expanded={rail} aria-label="Work navigation">
      <button className="mark" aria-label="New Decepticon engagement" title="New engagement" onClick={() => { selectWork(null); setError(""); }}><span className="brand-mark">D</span>{rail && <strong>Decepticon</strong>}</button>
      <button className="rail-action" title="New engagement" onClick={() => { selectWork(null); setError(""); }}><span>＋</span>{rail && "New engagement"}</button>
      <div className="rail-rule" />{rail && <span className="rail-heading">ENGAGEMENTS</span>}
      <nav className="rail-works" aria-label="Engagements">{works.map(work => <button key={work.id} className="rail-work" data-state={work.state} aria-current={selected === work.id || undefined} title={work.title} onClick={() => { selectWork(work.id); setError(""); }}><span className="rail-dot" />{rail && <span>{work.title}</span>}</button>)}</nav>
      <div className="rail-foot"><div className="atmosphere-picker" role="group" aria-label="Workspace background">{(["day", "night"] as const).map(value => <button key={value} type="button" className="atmosphere-option" aria-label={`${value} background`} aria-pressed={atmosphere === value} title={`${value[0].toUpperCase()}${value.slice(1)}`} onClick={() => chooseAtmosphere(value)}><span className={`atmosphere-icon ${value}`} /><span className="atmosphere-name">{value}</span></button>)}</div>{rail && <span className="rail-foot-label">On this device</span>}</div>
    </aside>
    <main className="workspace-surface" data-panel={panel}>
      <WorkGlassUnderlay />
      <section className="conversation" aria-label="Decepticon work conversation">
        <header className="conversation-header"><div className="conversation-title"><span className="eyebrow">ENGAGEMENT</span><h1>{active?.title ?? "New engagement"}</h1></div><div className="companion-identity"><AgentAvatar definition={coordinator} color="#b84150" size={active ? 52 : 108} label="Decepticon" still /><span className="presence"><span className="presence-dot" />Decepticon</span>{!active && <div className="welcome-hero"><h2>What would you like to assess?</h2><p>Tell Decepticon about an authorized engagement. Your first message creates local work.</p></div>}</div><button ref={panelTrigger} className="text-button" onClick={() => panel ? closePanel() : openPanel()} aria-label={panel ? "Hide engagement details" : "Show engagement details"} aria-expanded={panel}>{panel ? "Hide details" : "Engagement details"}</button></header>
        {browserPreview && <div className="preview-notice">Browser preview. Works here stay in this tab and are not sent to the native service.</div>}
        <div ref={transcript} className="transcript" role="log" tabIndex={0} aria-live="polite" onScroll={event => { const node = event.currentTarget; pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 8; }}>
          <div ref={content} className="transcript-content">
            {first && <div className="bubble-row user"><span className="speaker">You</span><div className="bubble">{first.content}</div></div>}
            {turns.map(turn => <Fragment key={turn.id}>{turn.request_id !== first?.request_id && <div className="bubble-row user"><span className="speaker">You</span><div className="bubble">{turn.user_content}</div></div>}{turn.assistant_content && <div className="bubble-row assistant"><span className="speaker">Decepticon</span><div className="bubble">{turn.assistant_content}</div></div>}</Fragment>)}
            {active && <div className="pending-note"><span className="pending-dot" />{browserPreview ? "Browser preview saves messages in this tab. AI intake is unavailable here." : turns.some(turn => turn.state === "uncertain" || turn.state === "blocked") ? "Intake needs review before continuing." : observationError ? <>Could not refresh intake. <button type="button" onClick={() => { setObservationError(""); setRefreshAttempt(value => value + 1); }}>Retry</button></> : status?.configured === false ? "AI intake is unavailable. Messages remain saved on this device." : turns.some(turn => turn.state === "pending" || turn.state === "running") ? "Decepticon is preparing a reply." : status === null ? "Checking AI intake readiness…" : "AI intake is ready."}</div>}
          </div>
        </div>
        <div ref={dock} className="composer-dock"><form className="composer" onSubmit={event => { event.preventDefault(); void send(); }}><WorkGlassUnderlay /><textarea ref={composer} aria-label="Message Decepticon" placeholder="Message Decepticon…" rows={2} value={draft.text} onChange={event => updateDraft({ text: event.target.value })} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); event.currentTarget.form?.requestSubmit(); } }} /><div className="composer-bottom"><span className="composer-context"><span className="context-dot" />{active ? stateLabel(active) : "New engagement"}</span><button type="submit" aria-label="Send message" disabled={!draft.text.trim() || busy || loading || loadFailed}>↑</button></div></form>{error && <p role="alert" className="error">{error}{loadFailed && <button type="button" onClick={() => { setLoading(true); setError(""); setLoadAttempt(value => value + 1); }}>Retry loading works</button>}</p>}</div>
      </section>
      {panel && <aside className="detail-panel" aria-label="Engagement details"><div className="detail-header"><strong>Engagement details</strong><button ref={panelClose} onClick={closePanel} aria-label="Close engagement details">×</button></div><div className="detail-section"><span className="eyebrow">CURRENT ENGAGEMENT</span><h2>{active?.title ?? "Start a conversation"}</h2><p>{active ? "Messages are saved on this device. Scope review will appear here when available." : "Your first message creates a private engagement on this device."}</p></div>{active && <div className="detail-section"><span className="eyebrow">STATUS</span><p>{stateLabel(active)}</p><p>Run and findings are unavailable until an approved scope and isolated sandbox exist.</p></div>}</aside>}
    </main>
  </div>;
}
