import { SampleApproval } from "./approval/sample-approval";
import { useWorkspaceView } from "./workspace-view";
import { ComposerActions, DraftSuggestions } from "./composer-actions";
import { ChatError, ExecutionLog, IntakeNotice } from "./chat-status";
import { SampleProgress } from "./review-activity";
import { EngagementHistory } from "./engagement-history";
import { DocumentBody } from "./document-body";
import { Group, Panel, Separator, usePanelRef } from "react-resizable-panels";
import { ReportCard, EngagementPanel } from "./engagement-panel";
import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useAtmosphereChrome } from "./atmosphere-chrome";
import { ComposerExecutionMode } from "./composer-execution-mode";
import { ComposerModelPicker } from "./composer-model-picker";
import { AtmosphereSwitch } from "./atmosphere-switch";
import { loadHabitatAtmosphere, saveHabitatAtmosphere, useHabitatPhase, type AtmospherePhase, type HabitatAtmosphere } from "./backdrop";
import { WelcomeSkink } from "./welcome-skink";
import { WelcomeMessage } from "./welcome-message";
import { workspaceChrome } from "./workspace-chrome";
import { DesktopMenubar } from "./desktop-menubar";
import { GlassNavigation } from "./glass-navigation";
import { WorkGlassUnderlay } from "./glass/underlay";
import { nativeMac, nativeWindows, WindowCaption } from "./window-caption";
import { WorkspaceSurface } from "./workspace-surface";
import { ChatComposer, JumpToLatest, useChatDock } from "./chat-workspace";
import { ArrowLeft, ArrowRight, PanelLeft, PanelRight } from "lucide-react";
import { IconArrowUp } from "./toolbar-icons";
import { browserPreview, createWork, executionRecord, firstMessage, intakeStatus, intakeTurn, listWorks, provisionWork, sendTurn, timeline, type ExecutionEvent, type FirstMessage, type IntakeStatus, type IntakeTurn, type Work } from "./work-api";

type Draft = { text: string; sendId?: string };
type Page = "chat" | "settings";
type HistoryEntry = { selected: string | null; page: Page };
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
  const toolPane = usePanelRef();
  const [notes] = useState(() => new Map<string | null, string>());
  const [view, updateView] = useWorkspaceView(selected);
  const panel = page === "chat" && view.open;
  const [positions] = useState(() => new Map<string, number>());
  const [rail, setRail] = useState(false);
  const searchInput = useRef<HTMLInputElement>(null);
  const railToggle = useRef<HTMLButtonElement>(null);
  const focusSearch = useRef(false);
  useLayoutEffect(() => {
    if (rail && focusSearch.current) {
      searchInput.current?.select();
      focusSearch.current = false;
    }
  }, [rail]);
  useEffect(() => {
    function searchShortcut(event: KeyboardEvent) {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey ||
          !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "k") return;
      event.preventDefault();
      if (rail) searchInput.current?.select();
      else {
        focusSearch.current = true;
        setRail(true);
      }
    }
    window.addEventListener("keydown", searchShortcut);
    return () => window.removeEventListener("keydown", searchShortcut);
  }, [rail]);
  const [notificationHost, setNotificationHost] = useState<HTMLDivElement | null>(null);
  const [habitat, setHabitat] = useState<HabitatAtmosphere>(loadHabitatAtmosphere);
  const atmosphere = useHabitatPhase(habitat);
  function chooseAtmosphere(value: AtmospherePhase) {
    setHabitat(value);
    saveHabitatAtmosphere(value);
  }
  useAtmosphereChrome(atmosphere);
  const transcript = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const dock = useRef<HTMLDivElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  const reportTrigger = useRef<HTMLButtonElement | null>(null);
  const panelClose = useRef<HTMLButtonElement>(null);
  const conversation = useRef<HTMLElement>(null);
  const selection = useRef(0);
  const executionRead = useRef<Promise<unknown> | null>(null);
  const active = works.find(work => work.id === selected) ?? null;
  const draftKey = selected ?? "new";
  const draft = drafts[draftKey] ?? { text: "" };
  const draftProps = { input: composer, draft: draft.text, onChange: (text: string) => updateDraft({ text }) };
  const showingExample = import.meta.env.DEV && browserPreview && !active && panel && view.example;
  const startingChat = !active && !showingExample;
  const canGoBack = history.index > 0;
  const canGoForward = history.index + 1 < history.entries.length;
  useEffect(() => {
    void workspaceChrome(true, atmosphere === "night", canGoBack, canGoForward, atmosphere).catch(cause => {
      setError(message(cause));
    });
  }, [atmosphere, canGoBack, canGoForward]);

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
    reportTrigger.current = null;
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
    reportTrigger.current = null;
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

  const detached = useChatDock(page === "chat" && !startingChat, transcript, content, dock, selected, showingExample);

  useLayoutEffect(() => {
    const input = composer.current;
    if (!input || CSS.supports("field-sizing", "content")) return;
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
  }, [draft.text, selected, page, showingExample]);

  useEffect(() => {
    if (!panel) return;
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape" && !event.defaultPrevented && !event.isComposing) closePanel(); };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [panel, selected]);
  function closePanel() {
    updateView({ open: false, example: false });
    const trigger = reportTrigger.current;
    reportTrigger.current = null;
    requestAnimationFrame(() => {
      const sampleEntry = trigger && conversation.current?.querySelector<HTMLButtonElement>(".start-sample button");
      (trigger?.isConnected ? trigger : sampleEntry ?? conversation.current)?.focus();
    });
  }
  function openDocument(id: string | null, trigger: HTMLButtonElement) {
    reportTrigger.current = trigger;
    updateView({ open: true, documentId: id, tool: "Report", example: id === null, reportSection: "Findings" });
    requestAnimationFrame(() => {
      panelClose.current?.focus();
      // The split changes the line wraps after the first layout.
      const log = transcript.current;
      if (id === null && log) log.scrollTop = log.scrollHeight;
    });
  }
  function openPanel() { updateView({ open: true }); requestAnimationFrame(() => panelClose.current?.focus()); }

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

  const lastEvent = execution.at(-1)?.content;
  const pauseShown = runStatus === "paused" && lastEvent?.type === "status" && lastEvent.status === "paused";
  const presence = showingExample ? "Sample review"
    : !active ? "Waiting for you"
    : observationError || historyError || executionError ? "Needs attention"
    : browserPreview ? "Saved in this tab"
    : runStatus === "paused" ? "Paused"
    : status?.configured === false ? "Intake unavailable"
    : turns.some(turn => turn.state === "pending" || turn.state === "running") ? "Preparing a reply"
    : stateLabel(active);
  const chatCurrent = page === "chat" && selected === null ? "page" : undefined;

  return <div className="desktop-companion" data-shell-release="manul-parity" data-atmosphere={atmosphere} data-habitat-phase={atmosphere} data-backdrop="habitat">
    <div className="desktop-habitat-layer" aria-hidden="true">
      <div className="desktop-habitat-tone" data-habitat-phase="day" />
      <div className="desktop-habitat-tone" data-habitat-phase="dusk" />
      <div className="desktop-habitat-tone" data-habitat-phase="night" />
    </div>
    <header className="desktop-toolbar" data-custom-caption={nativeWindows || nativeMac} data-overlay-titlebar={nativeMac || undefined} aria-label="Workspace navigation">
      <div className="desktop-toolbar-glass" role="group" aria-label="Workspace controls">
        <WorkGlassUnderlay radius={17} surface="control" />
        <button type="button" aria-label="Go back" disabled={!canGoBack} onClick={() => navigateHistory(-1)}><ArrowLeft /></button>
        <button type="button" aria-label="Go forward" disabled={!canGoForward} onClick={() => navigateHistory(1)}><ArrowRight /></button>
        <button type="button" ref={railToggle} className="sidebar-toggle" title="Search engagements (Ctrl/⌘ K)" aria-label={rail ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={rail} aria-controls="engagement-navigation" onClick={() => setRail(!rail)}>
          <PanelLeft />
        </button>
        {page === "chat" && <button type="button" aria-label="Engagement tools" title="Engagement tools"
          aria-expanded={panel} onClick={panel ? closePanel : openPanel}><PanelRight /></button>}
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
      {browserPreview && <span className="preview-notice">Browser preview · Tab-local data only</span>}
      {nativeWindows || nativeMac ? <>
        <div className="desktop-titlebar-drag" data-tauri-drag-region={nativeWindows || nativeMac ? true : undefined} aria-hidden="true" />
        {nativeWindows ? <WindowCaption notificationRef={setNotificationHost} onError={setError} /> : <div className="desktop-toolbar-glass desktop-titlebar-notifications" ref={setNotificationHost} />}
      </> : <div className="desktop-toolbar-glass desktop-titlebar-notifications" ref={setNotificationHost} />}
    </header>
    <div className="desktop-layout">
      <nav id="engagement-navigation" className="desktop-rail" data-expanded={rail} aria-label="Engagement navigation">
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
          <button type="button" aria-current={chatCurrent} aria-label="New engagement" title="New engagement" onClick={() => { selectWork(null); setError(""); }}><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.8" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg><span aria-hidden="true">New engagement</span></button>
          <button type="button" aria-current={page === "settings" ? "page" : undefined} aria-label="Settings" title="Settings" onClick={() => showPage("settings")}><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true"><circle cx="12" cy="12" r="3.2" /><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9c.3.6.9 1 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1Z" /></svg><span aria-hidden="true">Settings</span></button>
        </GlassNavigation>
        <div className="rail-rule" />
        <EngagementHistory key={String(rail)} input={searchInput} works={works} current={page === "chat" ? selected : null}
          loading={loading} failed={loadFailed}
          onDismiss={() => { setRail(false); railToggle.current?.focus(); }}
          onSelect={id => {
            selectWork(id);
            setError("");
            if (window.matchMedia("(max-width: 900px)").matches) setRail(false);
            const origin = document.activeElement;
            requestAnimationFrame(() => {
              if (document.activeElement === origin || document.activeElement === document.body) composer.current?.focus();
            });
          }} />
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
          <Group className="engagement-split" orientation="horizontal">
          <Panel id="conversation" minSize="340px">
          <div className="desktop-chat-pane" data-start={startingChat}>
            <header className="desktop-bar">
              <div className="desktop-identity desktop-companion-selector" data-glass-contact="decepticon">
                {canGoBack && active ? <button type="button" className="identity-back" aria-label="Back" onClick={() => navigateHistory(-1)}><ArrowLeft size={15} aria-hidden /></button> : null}
                <div className="desktop-companion-slots">
                  <WelcomeSkink size={168} />
                </div>
                <div className="desktop-identity-labels" data-paw-rest>
                  <WorkGlassUnderlay radius={22} surface="control" />
                  <span className="desktop-identity-name">Decepticon</span>
                  <span className={active || showingExample ? "desktop-presence" : "desktop-presence sr-only"} role="status">{presence}</span>
                </div>
              </div>
            </header>
            <section ref={conversation} className="desktop-conversation" data-workspace-page="chat" tabIndex={-1} aria-label="Decepticon engagement conversation">
              <h1 className="sr-only">{active?.title ?? "New engagement"}</h1>
              <div className="desktop-chat" data-dock={!startingChat}>
              <div ref={transcript} className="desktop-transcript" role="log" tabIndex={startingChat ? -1 : 0} aria-live="polite">
                <div ref={content} className="transcript-content">
                  {startingChat && <WelcomeMessage />}
                  {showingExample && <>
                    <div className="bubble-row user"><div className="bubble">Review staging access. Which controls still need evidence?</div></div>
                    <div className="sample-attachment"><SampleProgress /></div>
                    <div className="bubble-row assistant"><div className="bubble">
                      Two checks are still open. The audit policy omits the retention period, and the account directory lists no recovery contact.
                    </div></div>
                  </>}
                  {first && <div className="bubble-row user"><div className="bubble">{first.content}</div></div>}
                  {turns.map(turn => <Fragment key={turn.id}>{turn.request_id !== first?.request_id && <div className="bubble-row user"><div className="bubble">{turn.user_content}</div></div>}{turn.assistant_content && <div className="bubble-row assistant"><div className="bubble"><DocumentBody text={turn.assistant_content} />
                    {turn.assistant_content.length > 600 && <ReportCard title="Open in reader" description="Assistant response" onOpen={button => openDocument(turn.id, button)} />}
                  </div></div>}</Fragment>)}
                  {showingExample && <div className="sample-attachment">
                    <ReportCard title="Access review" description="Sample report · 2 findings" onOpen={button => openDocument(null, button)} />
                    <div className="draft-suggestions" role="group" aria-label="Sample sources">
                      <button type="button" onClick={() => updateView({ tool: "Report", reportSection: "Evidence" })}>View evidence</button>
                      <button type="button" onClick={() => updateView({ tool: "Browser" })}>Open sample browser</button>
                    </div>
                  </div>}
                  {showingExample && <SampleApproval />}
                  <ExecutionLog key={selected} events={execution} />
                  {runStatus && !pauseShown && <div className="pending-note">Run {runStatus}</div>}
                  {historyError && <ChatError message={"Could not read saved history. " + historyError} retry={retryObservation} />}
                  {executionError && <ChatError message={"Could not refresh execution. " + executionError} retry={retryObservation} />}
                  {observationError && <ChatError message={"Could not refresh intake. " + observationError} retry={retryObservation} />}
                  {active && !observationError && !historyError &&
                    <IntakeNotice preview={browserPreview} status={status} turns={turns} />}
                </div>
              </div>
              <div ref={dock} className="desktop-chat-dock">
                {!startingChat && detached && <JumpToLatest transcript={transcript} />}
                {showingExample ? (
                  <div className="example-heading draft-suggestions">
                    <span>Offline sample</span>
                    <button type="button" onClick={() => {
                      closePanel();
                      requestAnimationFrame(() => composer.current?.focus());
                    }}>Back to draft</button>
                  </div>
                ) : <ChatComposer desktop onSend={() => void send()} input={
                  <textarea ref={composer} data-slot="input-group-control" aria-label="Message Decepticon" aria-describedby="draft-shortcuts" placeholder="Message Decepticon…" rows={1} value={draft.text} onChange={event => updateDraft({ text: event.target.value })} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) { event.preventDefault(); event.currentTarget.form?.requestSubmit(); } }} />
                }>
                  <ComposerActions {...draftProps} />
                  <ComposerExecutionMode />
                  <ComposerModelPicker
                    disabled={busy || loading || loadFailed}
                    configured={status?.configured ?? null}
                    onOpenSettings={() => showPage("settings")}
                  />
                  <span className="sr-only" id="draft-shortcuts">Shift + Enter adds a line. Enter sends the message.</span>
                  <span className="desktop-composer-space" aria-hidden="true" />
                  <button type="submit" className="desktop-composer-action" data-action="send" aria-label="Send message" disabled={!draft.text.trim() || busy || loading || loadFailed}><IconArrowUp /></button>
                </ChatComposer>}
                {error && <p role="alert" className="error">{error}{loadFailed && <button type="button" onClick={() => { setLoading(true); setError(""); setLoadAttempt(value => value + 1); }}>Retry loading works</button>}</p>}
                {startingChat && <DraftSuggestions {...draftProps} />}
                {import.meta.env.DEV && browserPreview && startingChat && !loading && !loadFailed &&
                  <div className="start-sample">
                    <ReportCard title="Open sample report" onOpen={button => openDocument(null, button)} />
                  </div>}
              </div>
              </div>
            </section>
          </div>
          </Panel>
          {panel && <Separator className="tool-divider" aria-label="Resize workspace" />}
          {panel && <Panel id="workspace" defaultSize="58%" minSize="300px" panelRef={toolPane}>
            <EngagementPanel key={active?.id} work={active} status={active && stateLabel(active)}
              view={view} updateView={updateView} positions={positions}
              loadingDocument={!!selected && !first && !historyError}
              response={turns.find(turn => turn.work_id === active?.id && turn.id === view.documentId)?.assistant_content}
              notes={notes} closeRef={panelClose} onClose={closePanel}
              onResize={() => {
                const pane = toolPane.current;
                if (!pane) return;
                const { asPercentage, inPixels } = pane.getSize();
                // A narrow split may already be at the conversation's minimum.
                const max = Math.min(72, 100 - 340 * asPercentage / inPixels);
                const compact = Math.min(58, max - 10);
                pane.resize(asPercentage >= max - 1 ? compact + "%" : max + "%");
              }} />
          </Panel>}
          </Group>
        </>}
      </WorkspaceSurface>
    </div>
  </div>;
}
