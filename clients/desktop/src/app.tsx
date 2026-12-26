import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ComposerExecutionMode } from "./composer-execution-mode";
import { AtmosphereSwitch } from "./atmosphere-switch";
import { CompanionAvatar } from "./companion-avatar";
import { WelcomeSkink } from "./welcome-skink";
import { DesktopMenubar } from "./desktop-menubar";
import { GlassNavigation } from "./glass-navigation";
import { WorkGlassUnderlay } from "./glass/underlay";
import { nativeMac, nativeWindows, WindowCaption } from "./window-caption";
import { WorkspaceSurface } from "./workspace-surface";
import { IconArrowLeft, IconArrowRight } from "./toolbar-icons";
import { browserPreview, createWork, executionRecord, firstMessage, intakeStatus, intakeTurn, listWorks, provisionWork, sendTurn, timeline, type ExecutionEvent, type FirstMessage, type IntakeStatus, type IntakeTurn, type Work } from "./work-api";

type Draft = { text: string; sendId?: string };
type Atmosphere = "day" | "dusk" | "night";
type Page = "chat" | "settings";
type HistoryEntry = { selected: string | null; page: Page };

const ATMOSPHERE_KEY = "decepticon-desktop-atmosphere-v1";
function readAtmosphere(): Atmosphere {
  try {
    const saved = localStorage.getItem(ATMOSPHERE_KEY);
    if (saved === "day" || saved === "dusk" || saved === "night") return saved;
  } catch { return "day"; }
  return "day";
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
function executionText(event: ExecutionEvent) {
  const content = event.content;
  if (content.type === "ai_message" || content.type === "tool_result" || content.type === "bash_result") return [content.tool_name, content.phase, content.content].filter(Boolean).join(" ");
  if (content.type === "subagent_start" || content.type === "subagent_message" || content.type === "subagent_tool_call" || content.type === "subagent_tool_result" || content.type === "subagent_end") return [content.agent, content.tool_name, content.tool_args, content.status, content.content].filter(Boolean).join(" ");
  if (content.type === "ask_user_question") return content.questions?.map(question => {
    const options = question.options?.map(option => option.description ? `${option.label}: ${option.description}` : option.label).filter(Boolean).join(", ");
    return [question.header, question.question, options, question.multi_select ? "multi-select" : "", question.allow_other ? "allow other" : ""].filter(Boolean).join(" — ");
  }).filter(Boolean).join(" ") || "Question paused";
  if (content.type === "budget") return content.exhausted ? "Event budget exhausted" : `budget ${content.used_pct}% (${content.spent_usd} / ${content.cap_usd} USD)`;
  return [content.status, content.code, content.detail].filter(Boolean).join(" ") || event.kind;
}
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
  const [page, setPage] = useState<Page>("chat");
  const [history, setHistory] = useState<{ entries: HistoryEntry[]; index: number }>({ entries: [{ selected: null, page: "chat" }], index: 0 });
  const [first, setFirst] = useState<FirstMessage | null>(null);
  const [turns, setTurns] = useState<IntakeTurn[]>([]);
  const [execution, setExecution] = useState<ExecutionEvent[]>([]);
  const [runStatus, setRunStatus] = useState<string | null>(null);
  const [status, setStatus] = useState<IntakeStatus | null>(null);
  const [observationError, setObservationError] = useState("");
  const [historyError, setHistoryError] = useState("");
  const [executionError, setExecutionError] = useState("");
  const [refreshAttempt, setRefreshAttempt] = useState(0);
  const [drafts, setDrafts] = useState<Record<string, Draft>>(readDrafts);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [error, setError] = useState("");
  const [panel, setPanel] = useState(false);
  const [rail, setRail] = useState(false);
  const [alertsOpen, setAlertsOpen] = useState(false);
  const alertsRoot = useRef<HTMLDivElement>(null);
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
  const panelClose = useRef<HTMLButtonElement>(null);
  const conversation = useRef<HTMLElement>(null);
  const selection = useRef(0);
  const executionRead = useRef<Promise<unknown> | null>(null);
  const active = works.find(work => work.id === selected) ?? null;
  const draftKey = selected ?? "new";
  const draft = drafts[draftKey] ?? { text: "" };
  const canGoBack = history.index > 0;
  const canGoForward = history.index + 1 < history.entries.length;

  function updateDraft(value: Draft) {
    setDrafts(previous => {
      const next = { ...previous, [draftKey]: value };
      try { localStorage.setItem(DRAFT_KEY, JSON.stringify(next)); } catch { /* current window retains draft */ }
      return next;
    });
  }

  function remember(next: HistoryEntry) {
    setHistory(current => {
      const last = current.entries[current.index];
      if (last && last.selected === next.selected && last.page === next.page) return current;
      const entries = [...current.entries.slice(0, current.index + 1), next].slice(-48);
      return { entries, index: entries.length - 1 };
    });
  }

  function applyHistory(entry: HistoryEntry) {
    selection.current += 1;
    setRefreshAttempt(value => value + 1);
    setFirst(null);
    setTurns([]);
    setExecution([]);
    setRunStatus(null);
    setStatus(null);
    setObservationError("");
    setHistoryError("");
    setExecutionError("");
    setSelected(entry.selected);
    setPage(entry.page);
    setPanel(false);
  }

  function selectWork(id: string | null) {
    if (id === selected && page === "chat") return;
    applyHistory({ selected: id, page: "chat" });
    remember({ selected: id, page: "chat" });
  }

  function showPage(next: Page) {
    if (page === next) return;
    selection.current += 1;
    setRefreshAttempt(value => value + 1);
    setPage(next);
    setPanel(false);
    remember({ selected, page: next });
  }

  function retryObservation() {
    selection.current += 1;
    setObservationError("");
    setHistoryError("");
    setExecutionError("");
    setRefreshAttempt(value => value + 1);
  }

  function navigateHistory(offset: -1 | 1) {
    const index = history.index + offset;
    const entry = history.entries[index];
    if (!entry) return;
    setHistory(current => ({ ...current, index }));
    applyHistory(entry);
  }

  useEffect(() => {
    let alive = true;
    void listWorks().then(items => {
      if (!alive) return;
      setWorks(items);
      let remembered: string | null = null;
      try { remembered = localStorage.getItem(SELECTED_KEY); } catch { /* use first work */ }
      const next = remembered && items.some(item => item.id === remembered) ? remembered : items[0]?.id ?? null;
      applyHistory({ selected: next, page: "chat" });
      setHistory({ entries: [{ selected: next, page: "chat" }], index: 0 });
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
  }, [selected, page]);

  useEffect(() => {
    const generation = selection.current;
    let cancelled = false;
    const current = () => !cancelled && selection.current === generation;
    if (!selected || page !== "chat") { requestAnimationFrame(() => composer.current?.focus()); return; }
    void Promise.all([firstMessage(selected), timeline(selected)]).then(([entry, historyTurns]) => {
      if (!current()) return;
      setFirst(entry);
      setTurns(previous => mergeTurns(previous.filter(turn => turn.work_id === selected), historyTurns));
      setHistoryError("");
    }).catch(cause => { if (current()) setHistoryError(message(cause)); });
    void intakeStatus().then(readiness => {
      if (current()) setStatus(readiness);
    }).catch(cause => { if (current()) setObservationError(message(cause)); });
    return () => { cancelled = true; };
  }, [selected, page, refreshAttempt]);

  useEffect(() => {
    if (!selected || page !== "chat" || !first || observationError || historyError || status?.configured !== true) return;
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
        return;
      }
      if (!cancelled) timer = setTimeout(refresh, 1500);
    };
    timer = setTimeout(refresh, 1500);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [selected, page, first, turns, status?.configured, observationError, historyError, refreshAttempt]);

  useEffect(() => {
    if (!selected || page !== "chat") return;
    const generation = selection.current;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = async () => {
      // A selection change or retry invalidates the old result, but does not
      // start another native read until that request has settled.
      if (executionRead.current) await executionRead.current.catch(() => {});
      if (cancelled || selection.current !== generation) return;
      const request = executionRecord(selected);
      executionRead.current = request;
      try {
        const record = await request;
        if (cancelled || selection.current !== generation) return;
        setExecution(record.events);
        setRunStatus(record.status);
        setExecutionError("");
      } catch (cause) {
        if (!cancelled && selection.current === generation) setExecutionError(message(cause));
        return;
      } finally {
        executionRead.current = null;
      }
      timer = setTimeout(() => { void refresh(); }, 1500);
    };
    void refresh();
    return () => { cancelled = true; clearTimeout(timer); };
  }, [selected, page, refreshAttempt]);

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
  }, [selected, page]);

  useLayoutEffect(() => {
    const input = composer.current;
    if (!input) return;
    const resize = () => {
      input.style.height = "0px";
      input.style.height = `${Math.min(150, Math.max(36, input.scrollHeight))}px`;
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
  }, [draft.text, selected, page]);

  useEffect(() => {
    if (!alertsOpen) return;
    const close = (event: MouseEvent) => {
      if (!alertsRoot.current?.contains(event.target as Node)) setAlertsOpen(false);
    };
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") setAlertsOpen(false); };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", escape);
    };
  }, [alertsOpen]);
  useEffect(() => {
    if (!panel) return;
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") closePanel(); };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [panel]);
  function closePanel() { setPanel(false); requestAnimationFrame(() => conversation.current?.focus()); }
  function openPanel() { setPanel(true); requestAnimationFrame(() => panelClose.current?.focus()); }

  async function send() {
    const text = draft.text.trim();
    if (!text || busy || loading || page !== "chat") return;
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
        const historyTurns = await timeline(selected);
        if (stillViewingSource()) setTurns(previous => mergeTurns(previous, historyTurns));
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

  const presence = !active ? "Waiting for you" : browserPreview ? "Saved in this tab" : observationError || historyError || executionError ? "Needs attention" : status?.configured === false ? "Intake unavailable" : turns.some(turn => turn.state === "pending" || turn.state === "running") ? "Preparing a reply" : stateLabel(active);
  const chatCurrent = page === "chat" && selected === null ? "page" : undefined;

  return <div className="desktop-companion" data-shell-release="manul-parity" data-atmosphere={atmosphere} data-habitat-phase={atmosphere} data-backdrop="habitat" data-native-mac={nativeMac || undefined}>
    <div className="desktop-habitat-layer" aria-hidden="true">
      <div className="desktop-habitat-tone" data-habitat-phase="day" />
      <div className="desktop-habitat-tone" data-habitat-phase="dusk" />
      <div className="desktop-habitat-tone" data-habitat-phase="night" />
    </div>
    <header className="desktop-toolbar" data-custom-caption={nativeWindows} data-overlay-titlebar={nativeMac} aria-label="Workspace navigation">
      <div className="desktop-toolbar-glass" role="group" aria-label="Workspace controls">
        <WorkGlassUnderlay radius={17} surface="control" />
        <button type="button" aria-label="Go back" disabled={!canGoBack} onClick={() => navigateHistory(-1)}><IconArrowLeft /></button>
        <button type="button" aria-label="Go forward" disabled={!canGoForward} onClick={() => navigateHistory(1)}><IconArrowRight /></button>
        <button type="button" className="sidebar-toggle" aria-label={rail ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={rail} aria-controls="desktop-navigation" onClick={() => setRail(!rail)}>
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><rect x="3.5" y="5" width="17" height="14" rx="2.2" /><path d="M9 5v14" /></svg>
        </button>
        {nativeWindows ? <DesktopMenubar
          onNewEngagement={() => { selectWork(null); showPage("chat"); setError(""); }}
          onSettings={() => showPage("settings")}
          onToggleRail={() => setRail(value => !value)}
          onToggleDetails={() => page === "chat" ? (panel ? closePanel() : openPanel()) : undefined}
          onAtmosphere={chooseAtmosphere}
          onBack={() => navigateHistory(-1)}
          onForward={() => navigateHistory(1)}
          canGoBack={canGoBack}
          canGoForward={canGoForward}
        /> : null}
      </div>
      <div className="desktop-titlebar-drag" data-tauri-drag-region={nativeWindows || nativeMac ? true : undefined} aria-hidden="true" />
      {nativeWindows ? <WindowCaption notificationRef={alertsRoot} onError={setError}>
        <div className="desktop-alerts">
          <button type="button" aria-label="Alerts" aria-expanded={alertsOpen} aria-haspopup="dialog" onClick={() => setAlertsOpen(value => !value)}>
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><path d="M6 9a6 6 0 1 1 12 0c0 4 1.5 5.5 1.5 5.5H4.5S6 13 6 9Z" /><path d="M10 18.5a2 2 0 0 0 4 0" /></svg>
          </button>
          {alertsOpen ? <div className="desktop-alerts-menu" role="dialog" aria-label="Alerts">No alerts on this device.</div> : null}
        </div>
      </WindowCaption> : <div className="desktop-toolbar-glass desktop-caption-notifications" ref={alertsRoot} />}
    </header>
    <div className="desktop-layout">
      <nav className="desktop-rail" data-expanded={rail} aria-label="Engagement navigation">
        <div className="desktop-brand-row">
          <button type="button" className="desktop-rail-home-button" aria-label="Open Decepticon chat"
            aria-current={page === "chat" ? "page" : undefined} onClick={() => { showPage("chat"); setError(""); conversation.current?.focus(); }}>
            <span className="desktop-rail-home-icon" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="1.8"><path d="M4 11.5 12 5l8 6.5V19a1 1 0 0 1-1 1h-5v-6H10v6H5a1 1 0 0 1-1-1z" /></svg>
            </span>
            <span className="desktop-brand-reveal">Home</span>
          </button>
        </div>
        <GlassNavigation className="desktop-navigation" id="desktop-navigation" current={page === "settings" ? "settings" : selected ?? "new"}>
          <button type="button" aria-current={chatCurrent} aria-label="New engagement" title="New engagement" onClick={() => { selectWork(null); setError(""); }}><span className="rail-glyph" aria-hidden="true"><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.8"><path d="M12 5v14M5 12h14" /></svg></span><span>New engagement</span></button>
          <button type="button" aria-current={page === "settings" ? "page" : undefined} aria-label="Settings" title="Settings" onClick={() => showPage("settings")}><span className="rail-glyph" aria-hidden="true"><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.7"><circle cx="12" cy="12" r="3.2" /><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9c.3.6.9 1 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1Z" /></svg></span><span>Settings</span></button>
        </GlassNavigation>
        <div className="rail-rule" />
        {rail && <span className="rail-heading">Engagements</span>}
        <nav className="rail-works" aria-label="Engagements">{works.map(work => <button key={work.id} type="button" className="rail-work" data-state={work.state} aria-current={page === "chat" && selected === work.id ? "page" : undefined} title={work.title} onClick={() => { selectWork(work.id); setError(""); }}><span className="rail-dot" /><span>{work.title}</span></button>)}</nav>
        <div className="desktop-rail-atmosphere">
          <AtmosphereSwitch phase={atmosphere} onChange={chooseAtmosphere} />
        </div>
      </nav>
      <WorkspaceSurface panel={panel && page === "chat"}>
        {page === "settings" ? <section className="desktop-workspace-page" aria-label="Settings">
          <div className="desktop-workspace-page-frame">
            <header className="desktop-workspace-page-header"><h1>Settings</h1></header>
            <div className="desktop-workspace-page-content">
              <p>Model and local service setup stay on this device. The native host owns those settings. This shell does not open a cloud workspace.</p>
              {browserPreview && <p>Browser preview cannot save native settings. Engagement chat still uses the local work service when the native app is open.</p>}
            </div>
          </div>
        </section> : <>
          <div className="desktop-chat-pane">
            <header className="desktop-bar">
              <div className="desktop-identity">
                <div className="identity-mascot">
                  {canGoBack ? <button type="button" className="identity-back" aria-label="Back" onClick={() => navigateHistory(-1)}>‹</button> : null}
                  {!active ? <WelcomeSkink size={168} /> : <CompanionAvatar size={168} label="Security" />}
                </div>
                <div className="desktop-identity-labels">
                  <span className="desktop-identity-name">Security</span>
                  <span className="desktop-presence sr-only" role="status">{presence}</span>
                </div>
                {!active && <div className="welcome-card"><p>What would you like to assess? Tell Decepticon about an authorized engagement. Your first message creates local work.</p></div>}
              </div>
            </header>
            <section ref={conversation} className="desktop-conversation" tabIndex={-1} aria-label="Decepticon engagement conversation">
              <h1 className="sr-only">{active?.title ?? "New engagement"}</h1>
              {browserPreview && <div className="preview-notice">Browser preview. Works here stay in this tab and are not sent to the native service.</div>}
              <div ref={transcript} className="desktop-transcript" role="log" tabIndex={0} aria-live="polite" onScroll={event => { const node = event.currentTarget; pinned.current = node.scrollHeight - node.scrollTop - node.clientHeight < 8; }}>
                <div ref={content} className="transcript-content">
                  {first && <div className="bubble-row user"><div className="bubble">{first.content}</div></div>}
                  {turns.map(turn => <Fragment key={turn.id}>{turn.request_id !== first?.request_id && <div className="bubble-row user"><div className="bubble">{turn.user_content}</div></div>}{turn.assistant_content && <div className="bubble-row assistant"><div className="bubble">{turn.assistant_content}</div></div>}</Fragment>)}
                  {execution.map(event => <div key={event.sequence} className="bubble-row assistant"><div className="bubble">{executionText(event)}</div></div>)}
                  {runStatus && <div className="pending-note">Run {runStatus}</div>}
                  {historyError && <p role="alert" className="error">Could not read saved history. {historyError} <button type="button" onClick={retryObservation}>Retry</button></p>}
                  {executionError && <p role="alert" className="error">Could not refresh execution. {executionError} <button type="button" onClick={retryObservation}>Retry</button></p>}
                  {observationError && <p role="alert" className="error">Could not refresh intake. {observationError} <button type="button" onClick={retryObservation}>Retry</button></p>}
                  {active && !observationError && !historyError && <div className="pending-note"><span className="pending-dot" />{browserPreview ? "Browser preview saves messages in this tab. AI intake is unavailable here." : turns.some(turn => turn.state === "uncertain" || turn.state === "blocked") ? "Intake needs review before continuing." : status === null ? "Checking AI intake readiness…" : status.configured === false ? "AI intake is unavailable. Messages remain saved on this device." : turns.some(turn => turn.state === "pending" || turn.state === "running") ? "Decepticon is preparing a reply." : "AI intake is ready."}</div>}
                </div>
              </div>
              <div ref={dock} className="composer-dock">
                <form className="composer" onSubmit={event => { event.preventDefault(); void send(); }}>
                  <WorkGlassUnderlay radius={24} surface="panel" />
                  <textarea ref={composer} aria-label="Message Decepticon" placeholder="Message Decepticon…" rows={2} value={draft.text} onChange={event => updateDraft({ text: event.target.value })} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); event.currentTarget.form?.requestSubmit(); } }} />
                  <div className="composer-bottom">
                    <button type="button" className="composer-plus" aria-label="Focus message" onClick={() => composer.current?.focus()}>+</button>
                    <ComposerExecutionMode />
                    <span className="desktop-composer-space" aria-hidden="true" />
                    <button type="submit" className="desktop-composer-action" data-action="send" aria-label="Send message" disabled={!draft.text.trim() || busy || loading || loadFailed}>↑</button>
                  </div>
                </form>
                {error && <p role="alert" className="error">{error}{loadFailed && <button type="button" onClick={() => { setLoading(true); setError(""); setLoadAttempt(value => value + 1); }}>Retry loading works</button>}</p>}
              </div>
            </section>
          </div>
          {panel && <aside className="detail-panel" aria-label="Engagement details"><div className="detail-header"><strong>Engagement details</strong><button ref={panelClose} type="button" onClick={closePanel} aria-label="Close engagement details">×</button></div><div className="detail-section"><span className="eyebrow">CURRENT ENGAGEMENT</span><h2>{active?.title ?? "Start a conversation"}</h2><p>{active ? "Messages are saved on this device. Scope review will appear here when available." : "Your first message creates a private engagement on this device."}</p></div>{active && <div className="detail-section"><span className="eyebrow">STATUS</span><p>{stateLabel(active)}</p><p>Run and findings are unavailable until an approved scope and isolated sandbox exist.</p></div>}</aside>}
        </>}
      </WorkspaceSurface>
    </div>
  </div>;
}
