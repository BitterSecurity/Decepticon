import { useEffect, useRef, useState, type MouseEvent } from "react";
import { ArrowLeft, ArrowRight, Clock3, FolderKanban, Globe, MessageCircle, Moon, PanelLeft, PanelRight, Plus, ScanSearch, Settings, Sun, Sunset } from "lucide-react";
import { AgentAvatar } from "./agent-avatar";
import { LegacyPreview } from "./app";
import { agents, coordinator } from "./avatars";
import { RoeReviewCard } from "./roe-review-card";
import { nativeDesktop } from "./quantum";
import { WindowCaption } from "./window-caption";
import { WorkViewNavigation } from "./work-view-navigation";
import { WorkGlassUnderlay } from "./glass/underlay";
import { ConnectionSettings } from "./connection-settings";
import { readConnection, type ConnectionStatus } from "./connection-api";
import logo from "../../../assets/logo_banner.png";
import { activityPreview, browserFrameDetail, browserPreview, createWork, evidenceDetail, findingDetail, getFirstMessage, getWork, intakeTimeline, latestRoe, listWorks, observeRun, runHistory, provisionWork, roeApproval, sendIntakeTurn, startRun, startRunStatus, instrumentSelection, setInstrumentSelection, workDemo, type InstrumentSelection, type BrowserFrameDetail, type EvidenceDetail, type FindingDetail, type FirstMessage, type IntakeTurn, type RoeApproval, type RoeCandidate, type RunEvent, type RunEventData, type RunHistoryEntry, type RunSnapshot, type RunStartStatus, type Work } from "./work-api";

type ResultEvent = RunEvent & { data: Extract<RunEventData, { type: "finding" | "evidence" }> };
type WorkView = "conversation" | "findings" | "browser";
type Atmosphere = "local-time" | "day" | "dusk" | "night";
function localPhase(date: Date): Exclude<Atmosphere, "local-time"> {
  const minute = date.getHours() * 60 + date.getMinutes();
  return minute < 360 || minute >= 1170 ? "night" : minute >= 1050 ? "dusk" : "day";
}
function savedAtmosphere(): Atmosphere {
  try {
    const value = localStorage.getItem("decepticon-desktop-atmosphere");
    if (value === "day" || value === "dusk" || value === "night" || value === "local-time") return value;
  } catch { /* In-memory preference remains usable. */ }
  return "local-time";
}
function isResultEvent(event: RunEvent): event is ResultEvent {
  return event.data.type === "finding" || event.data.type === "evidence";
}

function evidenceImageType(bytes: Uint8Array): string | null {
  if (bytes.length >= 8 && [137, 80, 78, 71, 13, 10, 26, 10].every((byte, index) => bytes[index] === byte)) return "image/png";
  if (bytes.length >= 3 && bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255) return "image/jpeg";
  if (bytes.length >= 12 && String.fromCharCode(...bytes.slice(0, 4)) === "RIFF" && String.fromCharCode(...bytes.slice(8, 12)) === "WEBP") return "image/webp";
  return null;
}

function EvidenceContent({ detail }: { detail: EvidenceDetail }) {
  const [file, setFile] = useState<{ url: string; image: boolean } | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!detail.data_b64) return;
    try {
      const encoded = atob(detail.data_b64);
      const bytes = Uint8Array.from(encoded, char => char.charCodeAt(0));
      const mime = evidenceImageType(bytes);
      const url = URL.createObjectURL(new Blob([bytes], { type: mime ?? "application/octet-stream" }));
      setFile({ url, image: mime !== null });
      setError("");
      return () => URL.revokeObjectURL(url);
    } catch {
      setError("The saved binary evidence could not be opened.");
    }
  }, [detail.data_b64]);
  if (detail.text !== null) return <pre>{detail.text}</pre>;
  return <div className="work-evidence-binary">{error && <p role="alert">{error}</p>}{file?.image && <img src={file.url} alt={`Saved evidence: ${detail.path}`} />}{file && <a href={file.url} download={detail.path.split("/").at(-1) || "evidence.bin"}>Save evidence file</a>}</div>;
}

function BrowserFrameCard({ workId, event }: { workId: string; event: RunEvent }) {
  const [detail, setDetail] = useState<BrowserFrameDetail | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  async function open() {
    setLoading(true);
    setError("");
    try {
      const saved = await browserFrameDetail(workId, event.sequence);
      if (!saved) throw new Error("Saved capture is unavailable.");
      setDetail(saved);
    } catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    finally { setLoading(false); }
  }
  return <article className="work-browser-frame">
    <div className="work-browser-frame-meta"><span>Saved capture</span><time dateTime={event.created_at}>{event.created_at.slice(0, 19).replace("T", " ")}</time></div>
    {detail ? <img src={`data:image/png;base64,${detail.data_b64}`} alt={`Saved browser capture from ${event.created_at}`} /> : <div className="work-browser-frame-placeholder"><span>Browser image stored with this run</span><button type="button" disabled={loading} onClick={() => void open()}>{loading ? "Opening…" : "Open saved capture"}</button></div>}
    {detail && <p>{detail.width} × {detail.height} · {(detail.bytes / 1024).toFixed(0)} KiB · SHA-256 {detail.sha256.slice(0, 12)}…</p>}
    {error && <p role="alert">{error}</p>}
  </article>;
}

function BrowserInstrumentCard({ selected, busy, available, preview, activeRun, pendingStart, onToggle }: { selected: InstrumentSelection | null; busy: boolean; available: boolean; preview: boolean; activeRun: boolean; pendingStart: boolean; onToggle: () => void }) {
  return <section className="work-instrument-card" aria-label="Work instruments"><strong>Browser for this work</strong><p>{selected ? selected.browser_enabled ? activeRun ? "Selected. This change does not alter the saved run." : "Selected. Start will pin this choice with the approved scope." : "Off. Enable it if Decepticon needs the isolated browser." : "Checking this work's tools…"}</p><button type="button" disabled={!selected || busy || pendingStart || (!selected?.browser_enabled && !available && !preview)} onClick={onToggle}>{busy ? "Saving…" : selected?.browser_enabled ? "Turn browser off" : "Enable browser"}</button><small>{pendingStart ? "Start is being checked. You can change the selection after its outcome is known. " : ""}{preview ? "Synthetic preview · no sandbox or settings changed" : available ? "Actual availability is checked inside the work sandbox at Start." : "Set Obscura in device Connections before enabling."} Ghidra and BloodHound are unavailable in this build.</small></section>;
}

function ResultCard({ workId, event }: { workId: string; event: ResultEvent }) {
  const [open, setOpen] = useState(false);
  const [detail, setDetail] = useState<FindingDetail | EvidenceDetail | null>(null);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [retry, setRetry] = useState(0);
  const data = event.data;
  const readable = typeof data.revision === "number" && data.revision > 0;
  useEffect(() => {
    if (!open || !readable || detail) return;
    let active = true;
    setLoading(true);
    setError("");
    void (data.type === "finding" ? findingDetail(workId, event.sequence) : evidenceDetail(workId, event.sequence)).then(value => {
      if (!active) return;
      if (!value) setError("This saved revision is unavailable.");
      else setDetail(value);
      setLoading(false);
    }).catch(cause => {
      if (!active) return;
      setError(String(cause));
      setLoading(false);
    });
    return () => { active = false; };
  }, [workId, event.sequence, open, readable, detail, retry, data.type]);
  return <article className="work-result">
    <div><span className="work-result-kind">{data.type === "finding" ? "Finding" : "Evidence event"}</span>{data.type === "finding" && <span className="work-result-severity">{data.severity}</span>}</div>
    <h2>{data.type === "finding" ? data.title : data.label}</h2>
    <dl><dt>Record ID</dt><dd>{data.id}</dd><dt>Saved</dt><dd><time dateTime={event.created_at}>{event.created_at}</time></dd><dt>Event</dt><dd>{event.sequence}</dd></dl>
    {readable && <button type="button" className="work-result-open" aria-expanded={open} onClick={() => setOpen(value => !value)}>{open ? "Close record" : data.type === "finding" ? "Open saved finding" : "Open saved evidence"}</button>}
    {open && readable && <div className="work-result-detail">
      {loading && <p role="status">Opening protected revision…</p>}
      {error && <p role="alert">{error} <button type="button" onClick={() => setRetry(value => value + 1)}>Retry</button></p>}
      {detail && <><div className="work-result-detail-meta"><span>{"title" in detail ? `${detail.label} · revision ${detail.revision}` : `${detail.path} · finding revision ${detail.revision}`}</span><span>{workDemo ? "Synthetic browser preview" : `SHA-256 ${("content_hash" in detail ? detail.content_hash : detail.sha256).slice(0, 12)}…`}</span></div>{"markdown" in detail ? <pre>{detail.markdown}</pre> : <EvidenceContent detail={detail} />}</>}
    </div>}
  </article>;
}

function RunObservation({ event }: { event: RunEvent }) {
  const data = event.data;
  if (data.type === "specialist") {
    const agent = agents.find(item => item.id === data.agent);
    const label = agent?.label ?? data.agent.replaceAll("_", " ");
    return <article className="work-specialist-event"><div className="work-specialist-avatar">{agent && <AgentAvatar definition={agent.definition} color={agent.color} size={38} label={label} still />}</div><div><span>{label}</span><p>{data.phase === "started" ? "Specialist started" : "Specialist ended"}</p><small>Session {data.session_id} · {event.created_at}</small></div></article>;
  }
  if (data.type === "browser_frame") return <article className="work-event"><span>Saved browser capture</span><p>{(data.bytes / 1024).toFixed(0)} KiB · Open Browser to inspect.</p></article>;
  return <article className={data.type === "assistant" ? "work-message-assistant" : "work-event"}><span>{data.type === "assistant" ? "Decepticon · run" : data.type === "finding" ? `Finding · ${data.severity}` : data.type === "evidence" ? "Evidence" : data.type === "status" ? "Run status" : "Run progress"}</span><p>{data.type === "assistant" ? data.text : data.type === "progress" ? data.summary : data.type === "finding" ? data.title : data.type === "evidence" ? data.label : data.state}</p>{(data.type === "finding" || data.type === "evidence") && <small>Record ID: {data.id}</small>}</article>;
}

const statusText: Record<Work["state"], string> = {
  provisioning: "Preparing work",
  interviewing: "Awaiting scope intake",
  needs_attention: "Needs attention",
};
const PENDING_KEY = "decepticon-desktop-work-pending-v1";
const PENDING_TURN_KEY = "decepticon-desktop-intake-pending-v1";
const START_KEY = "decepticon-desktop-run-start-v1";
const settingsPreview = import.meta.env.DEV && new URLSearchParams(window.location.search).has("connections-preview");
type StartMarker = { workId: string; requestId: string; candidateId: string; sha: string; selectionRevision: number; browserEnabled: boolean };
function savedStart(id: string): StartMarker | null {
  try {
    const value = JSON.parse(localStorage.getItem(`${START_KEY}:${id}`) ?? "null") as StartMarker | null;
    return value?.workId === id && typeof value.requestId === "string" && typeof value.candidateId === "string" && typeof value.sha === "string" && Number.isInteger(value.selectionRevision) && typeof value.browserEnabled === "boolean" ? value : null;
  } catch { return null; }
}
type PendingCreate = { requestId: string; digest: string };
type PendingTurn = PendingCreate & { workId: string };

function pendingCreate(): PendingCreate | null {
  try {
    const value = JSON.parse(localStorage.getItem(PENDING_KEY) ?? "null") as Partial<PendingCreate> | null;
    return value && typeof value.requestId === "string" && /^[0-9a-f-]{36}$/.test(value.requestId) &&
      typeof value.digest === "string" && /^[0-9a-f]{64}$/.test(value.digest) ? value as PendingCreate : null;
  } catch { return null; }
}

function savePending(value: PendingCreate) { localStorage.setItem(PENDING_KEY, JSON.stringify(value)); }
function clearPending() { localStorage.removeItem(PENDING_KEY); }
function pendingTurn(): PendingTurn | null {
  try {
    const value = JSON.parse(localStorage.getItem(PENDING_TURN_KEY) ?? "null") as Partial<PendingTurn> | null;
    return value && typeof value.workId === "string" && typeof value.requestId === "string" && /^[0-9a-f-]{36}$/.test(value.requestId) && typeof value.digest === "string" && /^[0-9a-f]{64}$/.test(value.digest) ? value as PendingTurn : null;
  } catch { return null; }
}

async function messageDigest(content: string): Promise<string> {
  const bytes = new TextEncoder().encode(content);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
}

function failure(cause: unknown): string {
  return cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "Could not read the local work. Try again.";
}

async function readTimeline(id: string): Promise<IntakeTurn[]> {
  const turns: IntakeTurn[] = [];
  let after = 0;
  for (;;) {
    const page = await intakeTimeline(id, after, 1);
    if (page.length === 0) return turns;
    const turn = page[0];
    if (turn.sequence <= after) throw new Error("The saved timeline did not advance.");
    turns.push(turn);
    after = turn.sequence;
  }
}

export function App() {
  const [worksOpen, setWorksOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [railExpanded, setRailExpanded] = useState(false);
  const [atmosphere, setAtmosphere] = useState<Atmosphere>(savedAtmosphere);
  const [clockPhase, setClockPhase] = useState(() => localPhase(new Date()));
  const habitatPhase = atmosphere === "local-time" ? clockPhase : atmosphere;
  const [menu, setMenu] = useState<"file" | "edit" | "view" | "help" | null>(null);
  const menuTrigger = useRef<HTMLButtonElement | null>(null);
  const editTarget = useRef<HTMLInputElement | HTMLTextAreaElement | null>(null);
  function finishMenu(focus: "trigger" | "works" | "details" | "composer" | "edit" | "settings" = "trigger") {
    const trigger = menuTrigger.current;
    setMenu(null);
    window.requestAnimationFrame(() => {
      const target = focus === "works" ? document.querySelector<HTMLButtonElement>(".work-drawer-close")
        : focus === "details" ? document.querySelector<HTMLElement>("#work-details-panel")
          : focus === "composer" ? document.querySelector<HTMLTextAreaElement>("#work-draft")
            : focus === "edit" && editTarget.current?.isConnected ? editTarget.current
              : focus === "settings" ? document.querySelector<HTMLButtonElement>(".connection-panel button[aria-label='Close connection settings']")
                : trigger;
      target?.focus();
    });
  }
  const worksTrigger = useRef<HTMLButtonElement>(null);
  const worksReturn = useRef<HTMLElement | null>(null);
  const detailsTrigger = useRef<HTMLButtonElement>(null);
  const detailsReturn = useRef<HTMLElement | null>(null);
  const [legacy, setLegacy] = useState(false);
  const [connection, setConnection] = useState<ConnectionStatus | null>(null);
  const [connectionChecked, setConnectionChecked] = useState(workDemo);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsRequired, setSettingsRequired] = useState(false);
  const [works, setWorks] = useState<Work[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [first, setFirst] = useState<FirstMessage | null>(null);
  const [turns, setTurns] = useState<IntakeTurn[]>([]);
  const [run, setRun] = useState<RunSnapshot | null>(null);
  const [runEvents, setRunEvents] = useState<RunEvent[]>([]);
  const [viewedRunEvents, setViewedRunEvents] = useState<RunEvent[]>([]);
  const [viewedRunHasMore, setViewedRunHasMore] = useState(false);
  const [runs, setRuns] = useState<RunHistoryEntry[]>([]);
  const [runHistoryHasMore, setRunHistoryHasMore] = useState(false);
  const [viewedRun, setViewedRun] = useState<RunSnapshot | null>(null);
  const [runObserved, setRunObserved] = useState(false);
  const [navigation, setNavigation] = useState<{ views: WorkView[]; index: number }>({ views: ["conversation"], index: 0 });
  const workView = navigation.views[navigation.index];
  const canGoBack = navigation.index > 0;
  const canGoForward = navigation.index + 1 < navigation.views.length;
  function setWorkView(view: WorkView) {
    setNavigation(current => {
      if (current.views[current.index] === view) return current;
      const views = [...current.views.slice(Math.max(0, current.index - 48), current.index + 1), view];
      return { views, index: views.length - 1 };
    });
  }
  function navigateHistory(offset: -1 | 1) {
    setNavigation(current => {
      const index = current.index + offset;
      return index >= 0 && index < current.views.length ? { ...current, index } : current;
    });
  }
  useEffect(() => {
    try { localStorage.setItem("decepticon-desktop-atmosphere", atmosphere); } catch { /* Keep the session choice. */ }
    if (atmosphere !== "local-time") return;
    const sync = () => setClockPhase(localPhase(new Date()));
    sync();
    const timer = window.setInterval(sync, 15_000);
    window.addEventListener("focus", sync);
    document.addEventListener("visibilitychange", sync);
    return () => { window.clearInterval(timer); window.removeEventListener("focus", sync); document.removeEventListener("visibilitychange", sync); };
  }, [atmosphere]);
  useEffect(() => {
    if (!menu) return;
    const focus = window.requestAnimationFrame(() => document.querySelector<HTMLButtonElement>(".work-toolbar-menu button:not(:disabled)")?.focus());
    const close = (event: KeyboardEvent) => { if (event.key === "Escape") { setMenu(null); menuTrigger.current?.focus(); } };
    const outside = (event: PointerEvent) => { if (!(event.target instanceof Element && event.target.closest(".work-toolbar-glass"))) setMenu(null); };
    window.addEventListener("keydown", close);
    window.addEventListener("pointerdown", outside);
    return () => { window.cancelAnimationFrame(focus); window.removeEventListener("keydown", close); window.removeEventListener("pointerdown", outside); };
  }, [menu]);
  const [runError, setRunError] = useState("");
  const [runHasMore, setRunHasMore] = useState(false);
  const [runLoadingMore, setRunLoadingMore] = useState(false);
  const [startMarker, setStartMarker] = useState<StartMarker | null>(null);
  const [startStatus, setStartStatus] = useState<RunStartStatus | null>(null);
  const [startBusy, setStartBusy] = useState(false);
  const [instruments, setInstruments] = useState<InstrumentSelection | null>(null);
  const [instrumentBusy, setInstrumentBusy] = useState(false);
  const startFlight = useRef(false);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [loading, setLoading] = useState(true);
  const [nextOffset, setNextOffset] = useState(0);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [expanded, setExpanded] = useState(false);
  const [notice, setNotice] = useState("");
  const [reviewOpen, setReviewOpen] = useState(false);
  useEffect(() => {
    if (reviewOpen || (!worksOpen && !detailsOpen)) return;
    const closeDrawer = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (worksOpen) closeWorksDrawer();
        if (detailsOpen) closeDetailsDrawer();
      }
    };
    window.addEventListener("keydown", closeDrawer);
    return () => window.removeEventListener("keydown", closeDrawer);
  }, [worksOpen, detailsOpen, reviewOpen]);
  function closeWorksDrawer() {
    setWorksOpen(false);
    requestAnimationFrame(() => (worksReturn.current ?? worksTrigger.current)?.focus());
  }
  function closeDetailsDrawer() {
    setDetailsOpen(false);
    requestAnimationFrame(() => (detailsReturn.current ?? detailsTrigger.current)?.focus());
  }
  const [reviewCandidate, setReviewCandidate] = useState<RoeCandidate | null>(null);
  const [reviewApproval, setReviewApproval] = useState<RoeApproval | null | undefined>(undefined);
  const reviewReturn = useRef<HTMLElement | null>(null);
  const reviewClose = useRef<HTMLButtonElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  const selection = useRef(0);
  const runFlight = useRef<{ generation: number } | null>(null);
  const viewedRunId = useRef<string | null>(null);
  const viewedRunFlight = useRef(0);
  const listGeneration = useRef(0);
  const legacyButton = useRef<HTMLButtonElement>(null);
  const returnButton = useRef<HTMLButtonElement>(null);
  const wasLegacy = useRef(false);
  const selected = works.find(work => work.id === selectedId) ?? null;
  const displayRun = viewedRun ?? run;
  const displayEvents = viewedRun ? viewedRunEvents : runEvents;
  const displayHasMore = viewedRun ? viewedRunHasMore : runHasMore;
  const resultEvents = displayEvents.filter(isResultEvent);
  const draftKey = selectedId ?? "new";
  const draft = drafts[draftKey] ?? "";
  const completedTurnId = turns.filter(turn => turn.state === "completed").at(-1)?.id ?? null;
  const latestTurnSequence = turns.at(-1)?.sequence ?? null;
  const reviewStale = reviewCandidate !== null && (reviewCandidate.context_turn_sequence === null || latestTurnSequence !== reviewCandidate.context_turn_sequence || turns.some(turn => turn.state !== "completed"));
  const intakeLocked = selected !== null && reviewApproval !== null;
  const startMarkerMatchesRun = !!startMarker && run?.client_request_id === startMarker.requestId;
  const canStart = !workDemo && instruments !== null && selected?.state === "interviewing" && runObserved && !detailLoading && !busy && !startBusy &&
    reviewCandidate !== null && reviewApproval?.publication_state === "approved" &&
    reviewCandidate.id === reviewApproval.candidate_id && reviewCandidate.sha256 === reviewApproval.sha256 &&
    !reviewStale && turns.every(turn => turn.state === "completed") && (run === null || run.state === "ended") && (!startMarker || (startMarkerMatchesRun && run?.state === "ended"));
  const instrumentStartPending = !!startMarker && ((!startMarkerMatchesRun && startStatus?.state !== "rejected") || run?.state === "pending");

  async function readRun(id: string, generation: number, afterSequence = 0, replace = false) {
    if (runFlight.current?.generation === generation) return;
    const flight = { generation };
    runFlight.current = flight;
    try {
      const observation = await observeRun(id, afterSequence);
      if (generation !== selection.current || runFlight.current !== flight) return;
      setRun(observation.run);
      setRunEvents(current => {
        if (replace || observation.run?.intent_id !== run?.intent_id || observation.run?.generation !== run?.generation) {
          return observation.events;
        }
        return [...current, ...observation.events.filter(event => event.sequence > (current.at(-1)?.sequence ?? 0))];
      });
      setRunHasMore(observation.events.length === 4);
      if (replace || observation.run?.intent_id !== run?.intent_id) {
        const page = await runHistory(id);
        if (generation === selection.current) { setRuns(page); setRunHistoryHasMore(page.length === 20); }
      }
      setRunError("");
      setRunObserved(true);
    } catch (cause) {
      if (generation === selection.current && runFlight.current === flight) setRunError(failure(cause));
    } finally {
      if (runFlight.current === flight) runFlight.current = null;
    }
  }

  function openReview(event: MouseEvent<HTMLElement>) {
    reviewReturn.current = event.currentTarget;
    setReviewOpen(true);
  }
  function closeReview() {
    setReviewOpen(false);
    requestAnimationFrame(() => reviewReturn.current?.focus());
  }
  useEffect(() => {
    if (!reviewOpen) return;
    reviewClose.current?.focus();
    const onEscape = (event: KeyboardEvent) => { if (event.key === "Escape") closeReview(); };
    window.addEventListener("keydown", onEscape);
    return () => window.removeEventListener("keydown", onEscape);
  }, [reviewOpen]);

  useEffect(() => {
    if (workDemo || !selectedId || !turns.some(turn => turn.state === "pending" || turn.state === "running")) return;
    let cancelled = false;
    const timer = window.setInterval(() => {
      const id = selectedId;
      const generation = selection.current;
      void readTimeline(id).then(timeline => {
        if (!cancelled && generation === selection.current) setTurns(timeline);
      }).catch(cause => {
        if (!cancelled && generation === selection.current) setError(failure(cause));
      });
    }, 2000);
    return () => { cancelled = true; window.clearInterval(timer); };
  }, [selectedId, turns, workDemo]);

  useEffect(() => {
    if (!selectedId || run?.state !== "claimed") return;
    const id = selectedId;
    const generation = selection.current;
    const timer = window.setInterval(() => {
      void readRun(id, generation, runEvents.at(-1)?.sequence ?? 0);
    }, 2000);
    return () => window.clearInterval(timer);
  }, [selectedId, run?.state, runEvents]);

  useEffect(() => {
    if (!selectedId || !startMarker || workDemo || (startMarkerMatchesRun && run?.state !== "pending") || (startStatus?.state === "rejected" && !startMarkerMatchesRun)) return;
    const id = selectedId;
    const generation = selection.current;
    const poll = async () => {
      try {
        const [status] = await Promise.all([startRunStatus(id, startMarker.requestId), readRun(id, generation, 0, true)]);
        if (generation === selection.current) setStartStatus(status);
      } catch (cause) {
        if (generation === selection.current) setError(`Start outcome is unknown. Inspect the saved run before another attempt. ${failure(cause)}`);
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 2000);
    return () => window.clearInterval(timer);
  }, [selectedId, startMarker?.requestId, startStatus?.state, run?.intent_id, run?.state, workDemo]);

  async function selectWork(id: string, fromRefresh = false) {
    if (!fromRefresh) { ++listGeneration.current; setLoading(false); }
    const generation = ++selection.current;
    runFlight.current = null;
    ++viewedRunFlight.current;
    viewedRunId.current = null;
    setSelectedId(id);
    if (!fromRefresh) setWorkView("conversation");
    setReviewOpen(false);
    setReviewCandidate(null);
    setReviewApproval(undefined);
    setFirst(null);
    setTurns([]);
    setRun(null);
    setRunEvents([]);
    setViewedRunEvents([]);
    setViewedRunHasMore(false);
    setRuns([]);
    setRunHistoryHasMore(false);
    setViewedRun(null);
    setRunObserved(false);
    setRunError("");
    setRunHasMore(false);
    setRunLoadingMore(false);
    setStartMarker(savedStart(id));
    setStartStatus(null);
    setInstruments(null);
    setInstrumentBusy(false);
    setExpanded(false);
    setError("");
    setDetailLoading(true);
    try {
      const [work, message, timeline, selectedInstruments] = await Promise.all([getWork(id), getFirstMessage(id), readTimeline(id), instrumentSelection(id)]);
      if (generation !== selection.current) return;
      setWorks(current => current.map(item => item.id === id ? work : item));
      setFirst(message);
      setTurns(timeline);
      setInstruments(selectedInstruments);
      void readRun(id, generation, 0, true);
    } catch (cause) {
      if (generation === selection.current) setError(failure(cause));
    } finally {
      if (generation === selection.current) setDetailLoading(false);
    }
  }

  async function refresh(selectFirst = false) {
    const generation = ++listGeneration.current;
    setLoading(true);
    setError("");
    try {
      const page = await listWorks();
      if (generation !== listGeneration.current) return;
      setWorks(current => {
        const selected = current.find(work => work.id === selectedId);
        return selected && !page.some(work => work.id === selected.id) ? [...page, selected] : page;
      });
      setNextOffset(page.length);
      setHasMore(page.length === 100);
      if (selectFirst && page[0] && !pendingCreate()) await selectWork(page[0].id, true);
      else if (selectFirst && pendingCreate()) setNotice("A previous send may already be saved. Re-enter the same message to retry it safely.");
    } catch (cause) { if (generation === listGeneration.current) setError(failure(cause)); }
    finally { if (generation === listGeneration.current) setLoading(false); }
  }

  useEffect(() => {
    if (workDemo) { void refresh(true); if (settingsPreview) setSettingsOpen(true); return; }
    void readConnection().then(status => {
      setConnection(status);
      if (status.ready) void refresh(true);
      else { setLoading(false); setSettingsRequired(true); setSettingsOpen(true); }
      setConnectionChecked(true);
    }).catch(cause => {
      setLoading(false);
      setError(`Local connections need attention. ${failure(cause)}`);
      setSettingsRequired(true);
      setSettingsOpen(true);
      setConnectionChecked(true);
    });
  }, []);

  useEffect(() => {
    if (legacy) {
      returnButton.current?.focus();
      const onEscape = (event: KeyboardEvent) => { if (event.key === "Escape") setLegacy(false); };
      window.addEventListener("keydown", onEscape);
      wasLegacy.current = true;
      return () => window.removeEventListener("keydown", onEscape);
    }
    if (wasLegacy.current) legacyButton.current?.focus();
  }, [legacy]);

  async function loadMore() {
    if (loadingMore || !hasMore) return;
    const generation = listGeneration.current;
    setLoadingMore(true);
    setError("");
    try {
      const page = await listWorks(nextOffset);
      if (generation !== listGeneration.current) return;
      setWorks(current => [...current, ...page.filter(work => !current.some(item => item.id === work.id))]);
      setNextOffset(current => current + page.length);
      setHasMore(page.length === 100);
    } catch (cause) { if (generation === listGeneration.current) setError(failure(cause)); }
    finally { setLoadingMore(false); }
  }

  async function loadMoreRun() {
    if (!selectedId || !(workView !== "conversation" ? displayHasMore : runHasMore) || runLoadingMore || runFlight.current?.generation === selection.current) return;
    const id = selectedId;
    const generation = selection.current;
    const viewedIntentId = workView !== "conversation" ? viewedRun?.intent_id : undefined;
    const viewedFlight = viewedRunFlight.current;
    const events = viewedIntentId ? viewedRunEvents : runEvents;
    setRunLoadingMore(true);
    try {
      if (viewedIntentId) {
        const observation = await observeRun(id, events.at(-1)?.sequence ?? 0, 4, viewedIntentId);
        if (generation === selection.current && viewedFlight === viewedRunFlight.current && viewedRunId.current === viewedIntentId) {
          setViewedRunEvents(current => [...current, ...observation.events]);
          setViewedRunHasMore(observation.events.length === 4);
        }
      } else await readRun(id, generation, events.at(-1)?.sequence ?? 0);
    }
    finally { if (generation === selection.current && viewedFlight === viewedRunFlight.current) setRunLoadingMore(false); }
  }

  async function viewRun(intentId: string | null) {
    if (!selectedId) return;
    const generation = selection.current;
    const flight = ++viewedRunFlight.current;
    const previous = viewedRunId.current;
    viewedRunId.current = intentId;
    setRunLoadingMore(true);
    try {
      const observation = await observeRun(selectedId, 0, 4, intentId ?? undefined);
      if (generation !== selection.current || flight !== viewedRunFlight.current) return;
      setViewedRun(intentId ? observation.run : null);
      setViewedRunEvents(intentId ? observation.events : []);
      setViewedRunHasMore(intentId ? observation.events.length === 4 : false);
      setRunError("");
    } catch (cause) {
      if (generation === selection.current && flight === viewedRunFlight.current) {
        viewedRunId.current = previous;
        setRunError(failure(cause));
      }
    }
    finally { if (generation === selection.current && flight === viewedRunFlight.current) setRunLoadingMore(false); }
  }

  async function loadOlderRuns() {
    if (!selectedId || !runHistoryHasMore || runs.length === 0) return;
    const generation = selection.current;
    try {
      const page = await runHistory(selectedId, runs.at(-1)!.sequence);
      if (generation === selection.current) {
        setRuns(current => [...current, ...page]);
        setRunHistoryHasMore(page.length === 20);
      }
    } catch (cause) { if (generation === selection.current) setRunError(failure(cause)); }
  }

  function newWork() {
    if (busy) return;
    try { clearPending(); }
    catch { setError("Could not reset the previous send. Retry after local storage is available."); return; }
    ++listGeneration.current;
    ++selection.current;
    runFlight.current = null;
    ++viewedRunFlight.current;
    viewedRunId.current = null;
    setLoading(false);
    setSelectedId(null);
    setWorkView("conversation");
    setReviewOpen(false);
    setReviewCandidate(null);
    setReviewApproval(undefined);
    setFirst(null);
    setTurns([]);
    setRun(null);
    setRunEvents([]);
    setRuns([]);
    setRunHistoryHasMore(false);
    setViewedRun(null);
    setViewedRunEvents([]);
    setViewedRunHasMore(false);
    setRunObserved(false);
    setRunError("");
    setRunHasMore(false);
    setRunLoadingMore(false);
    setStartMarker(null);
    setStartStatus(null);
    setInstruments(null);
    setExpanded(false);
    setError("");
    setNotice("");
    requestAnimationFrame(() => composer.current?.focus());
  }

  function changeDraft(value: string) {
    setDrafts(current => ({ ...current, [draftKey]: value }));
  }

  async function reconcileWorkState(id: string) {
    try {
      const latest = await getWork(id);
      setWorks(current => current.map(work => work.id === latest.id ? latest : work));
    } catch { return; }
  }

  async function sendFirst() {
    if (selectedId || busy || !draft.trim()) return;
    const content = draft;
    ++listGeneration.current;
    setLoading(false);
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const digest = await messageDigest(content);
      const previous = pendingCreate();
      const requestId = previous?.digest === digest ? previous.requestId : crypto.randomUUID();
      savePending({ requestId, digest });
      const created = await createWork(requestId, content);
      setDrafts(current => ({ ...current, new: "" }));
      setWorks(current => [created, ...current.filter(work => work.id !== created.id)]);
      let markerClearFailed = false;
      try { clearPending(); }
      catch { markerClearFailed = true; }
      await selectWork(created.id);
      try {
        const ready = await provisionWork(created.id);
        setWorks(current => current.map(work => work.id === ready.id ? ready : work));
        setNotice(workDemo ? "Preview preparation complete. No local directories were created." : "Work saved and its local paths are ready.");
        if (markerClearFailed) setError(current => `${current ? `${current} ` : ""}Work was saved, but the pending send marker could not be cleared.`);
      } catch (cause) {
        await reconcileWorkState(created.id);
        setError(`Work was saved. ${failure(cause)} You can retry preparation here.${markerClearFailed ? " The pending send marker could not be cleared." : ""}`);
      }
    } catch (cause) { setError(`${failure(cause)} Retry this exact message to recover a work that may already be saved.`); }
    finally { setBusy(false); }
  }

  async function sendMessage() {
    if (!selectedId) { await sendFirst(); return; }
    if (busy || !draft.trim() || selected?.state !== "interviewing" || reviewApproval !== null) return;
    const id = selectedId;
    const generation = selection.current;
    const content = draft;
    setBusy(true);
    setError("");
    try {
      const digest = await messageDigest(content);
      const previous = pendingTurn();
      const requestId = previous?.workId === id && previous.digest === digest ? previous.requestId : crypto.randomUUID();
      localStorage.setItem(PENDING_TURN_KEY, JSON.stringify({ workId: id, requestId, digest }));
      await sendIntakeTurn(id, requestId, content);
      const timeline = await readTimeline(id);
      if (generation === selection.current) {
        setTurns(timeline);
        setDrafts(current => ({ ...current, [id]: "" }));
      }
      localStorage.removeItem(PENDING_TURN_KEY);
      setNotice(workDemo ? "Synthetic preview reply shown. No native model was called." : "Message saved. Decepticon is preparing a reply.");
    } catch (cause) {
      setError(`${failure(cause)} Retry the same message to avoid a duplicate turn.`);
    } finally { setBusy(false); }
  }

  async function prepare() {
    if (!selectedId || busy) return;
    const id = selectedId;
    setBusy(true);
    setError("");
    try {
      const ready = await provisionWork(id);
      setWorks(current => current.map(work => work.id === ready.id ? ready : work));
      setNotice(workDemo ? "Preview preparation complete. No local directories were created." : "Local work paths are ready.");
    } catch (cause) {
      await reconcileWorkState(id);
      setError(failure(cause));
    }
    finally { setBusy(false); }
  }

  async function beginRun() {
    if (!selectedId || !canStart || !reviewCandidate || !instruments || startFlight.current) return;
    startFlight.current = true;
    const id = selectedId;
    const generation = selection.current;
    setStartBusy(true);
    setError("");
    try {
      const [candidate, approval, selectedInstruments] = await Promise.all([latestRoe(id), roeApproval(id), instrumentSelection(id)]);
      if (!candidate || !approval || candidate.id !== reviewCandidate.id || candidate.sha256 !== reviewCandidate.sha256 ||
          approval.publication_state !== "approved" || approval.candidate_id !== candidate.id || approval.sha256 !== candidate.sha256 ||
          candidate.context_turn_sequence !== latestTurnSequence) {
        throw new Error("Scope changed. Review the current authorization before starting.");
      }
      if (selectedInstruments.revision !== instruments.revision || selectedInstruments.browser_enabled !== instruments.browser_enabled) throw new Error("Instrument selection changed. Review it before starting.");
      const marker = { workId: id, requestId: crypto.randomUUID(), candidateId: candidate.id, sha: candidate.sha256, selectionRevision: instruments.revision, browserEnabled: instruments.browser_enabled };
      localStorage.setItem(`${START_KEY}:${id}`, JSON.stringify(marker));
      if (generation === selection.current) {
        setStartMarker(marker);
        ++viewedRunFlight.current;
        viewedRunId.current = null;
        setViewedRun(null);
        setRun(null);
        setRunEvents([]);
        setViewedRunEvents([]);
        setViewedRunHasMore(false);
      }
      const status = await startRun(id, marker.requestId, marker.candidateId, marker.sha, marker.selectionRevision);
      if (generation === selection.current) setStartStatus(status);
    } catch (cause) {
      if (generation === selection.current) setError(`Start may have been received. Inspect run status before another attempt. ${failure(cause)}`);
    } finally {
      startFlight.current = false;
      if (generation === selection.current) setStartBusy(false);
    }
  }

  async function toggleBrowser() {
    if (!selectedId || !instruments || instrumentBusy || instrumentStartPending) return;
    const id = selectedId;
    const generation = selection.current;
    setInstrumentBusy(true);
    setError("");
    try {
      const next = await setInstrumentSelection(id, crypto.randomUUID(), instruments.revision, !instruments.browser_enabled);
      if (generation === selection.current) setInstruments(next);
    } catch (cause) { if (generation === selection.current) setError(failure(cause)); }
    finally { if (generation === selection.current) setInstrumentBusy(false); }
  }

  function resetRejectedStart() {
    if (!selectedId || startStatus?.state !== "rejected" || (run && run.state !== "ended")) return;
    try { localStorage.removeItem(`${START_KEY}:${selectedId}`); }
    catch { setError("Could not clear the saved Start marker."); return; }
    setStartMarker(null);
    setStartStatus(null);
    setReviewOpen(true);
  }

  async function reviewUnknownStart() {
    if (!selectedId || !startMarker || startStatus?.state !== "unknown" || !reviewOpen) return;
    const id = selectedId;
    const observation = await observeRun(id);
    if (observation.run?.client_request_id === startMarker.requestId || (observation.run && observation.run.state !== "ended")) { setRun(observation.run); return; }
    try { localStorage.removeItem(`${START_KEY}:${id}`); }
    catch { setError("Could not clear the uncertain Start marker."); return; }
    setStartMarker(null);
    setStartStatus(null);
    setNotice("No durable run was found. Review the current scope before choosing Start again.");
  }

  if (!connectionChecked && !workDemo) return <div className="connection-loading" role="status">Checking local connections…</div>;

  if (settingsOpen && (!workDemo || settingsPreview)) return <ConnectionSettings
    key={`${connection?.source ?? "new"}-${connection?.profile?.model_base_url ?? ""}`}
    status={connection} required={settingsRequired || settingsPreview} previewOnly={settingsPreview}
    onClose={() => setSettingsOpen(false)} onSaved={status => {
      setConnection(status);
      if (!status.restart_required) {
        setSettingsRequired(false);
        setSettingsOpen(false);
        void refresh(true);
      }
    }} />;

  if (import.meta.env.DEV && legacy) return <><LegacyPreview /><button className="work-return" ref={returnButton} type="button" onClick={() => setLegacy(false)}>← Back to works</button></>;

  const shown = first?.content && first.content.length > 10_000 && !expanded ? `${first.content.slice(0, 10_000)}…` : first?.content;
  return <div className={`work-shell ${reviewOpen ? "with-review" : ""} ${worksOpen ? "works-open" : ""} ${detailsOpen || reviewOpen ? "details-open" : ""} ${railExpanded ? "rail-expanded" : ""}`} data-habitat-phase={habitatPhase} onFocusCapture={event => { if (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement) editTarget.current = event.target; }}>
    <div className="work-habitat-layer" aria-hidden="true"><div data-phase="day" /><div data-phase="dusk" /><div data-phase="night" /></div>
    <header className="work-desktop-toolbar" aria-label="Workspace navigation">
      <div className="work-toolbar-glass" role="group" aria-label="Workspace controls">
        <button type="button" aria-label="Go back" disabled={!canGoBack} onClick={() => navigateHistory(-1)}><ArrowLeft size={15} aria-hidden="true" /></button>
        <button type="button" aria-label="Go forward" disabled={!canGoForward} onClick={() => navigateHistory(1)}><ArrowRight size={15} aria-hidden="true" /></button>
        <button type="button" aria-label={railExpanded ? "Collapse sidebar" : "Expand sidebar"} aria-expanded={railExpanded} onClick={() => setRailExpanded(value => !value)}><PanelLeft size={16} aria-hidden="true" /></button>
        {(["file", "edit", "view", "help"] as const).map(name => <button key={name} type="button" aria-haspopup="menu" aria-expanded={menu === name} onClick={event => { menuTrigger.current = event.currentTarget; setMenu(current => current === name ? null : name); }}>{name[0].toUpperCase() + name.slice(1)}</button>)}
        {menu && <div className="work-toolbar-menu" role="menu" aria-label={`${menu} menu`} onKeyDown={event => {
          if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
          event.preventDefault();
          const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
          const current = items.indexOf(document.activeElement as HTMLButtonElement);
          items[(current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length]?.focus();
        }}>
          {menu === "file" && <><button role="menuitem" type="button" onClick={() => { worksReturn.current = menuTrigger.current; setWorksOpen(true); finishMenu("works"); }}>Works</button><button role="menuitem" type="button" disabled={busy} onClick={() => { newWork(); finishMenu("composer"); }}>New work</button></>}
          {menu === "edit" && <><button role="menuitem" type="button" onClick={() => { if (editTarget.current?.isConnected) editTarget.current.focus(); document.execCommand("copy"); finishMenu(editTarget.current?.isConnected ? "edit" : "trigger"); }}>Copy</button><button role="menuitem" type="button" onClick={() => { if (editTarget.current?.isConnected) editTarget.current.focus(); document.execCommand("selectAll"); finishMenu(editTarget.current?.isConnected ? "edit" : "trigger"); }}>Select all</button></>}
          {menu === "view" && <><button role="menuitem" type="button" disabled={!selected} onClick={() => { setWorkView("conversation"); finishMenu(); }}>Chat</button><button role="menuitem" type="button" disabled={!selected} onClick={() => { setWorkView("findings"); finishMenu(); }}>Findings</button><button role="menuitem" type="button" disabled={!selected} onClick={() => { setWorkView("browser"); finishMenu(); }}>Browser</button></>}
          {menu === "help" && <><button role="menuitem" type="button" onClick={() => { detailsReturn.current = menuTrigger.current; setDetailsOpen(true); finishMenu("details"); }}>Work details</button>{!workDemo && <button role="menuitem" type="button" onClick={() => { setSettingsOpen(true); finishMenu("settings"); }}>Connections</button>}</>}
        </div>}
      </div>
      <span className="work-toolbar-title" data-tauri-drag-region>Decepticon · {selected?.title ?? "New work"}</span>
      {nativeDesktop() && navigator.userAgent.includes("Windows") && <>
        <div className="work-titlebar-drag" data-tauri-drag-region aria-hidden="true" />
        <WindowCaption onError={setError} />
      </>}
    </header>
    <nav className="work-icon-rail" data-expanded={railExpanded} aria-label="Desktop navigation">
      <AgentAvatar definition={coordinator} color="#e77968" size={46} label="Decepticon coordinator" still />
      <button ref={worksTrigger} type="button" aria-label="Show works" aria-controls="work-list-panel" aria-expanded={worksOpen} onClick={event => { if (worksOpen) closeWorksDrawer(); else { worksReturn.current = event.currentTarget; setWorksOpen(true); } }}><span aria-hidden="true"><FolderKanban size={21} strokeWidth={1.7} /></span><span>Works</span></button>
      <button type="button" aria-label="New work" disabled={busy} onClick={() => { newWork(); if (worksOpen) closeWorksDrawer(); }}><span aria-hidden="true"><Plus size={22} strokeWidth={1.7} /></span><span>New work</span></button>
      <WorkViewNavigation current={selected ? workView : null}>
        <button type="button" aria-label="Conversation" aria-current={selected && workView === "conversation" ? "page" : undefined} disabled={!selected} onClick={() => setWorkView("conversation")}><span aria-hidden="true"><MessageCircle size={21} strokeWidth={1.7} /></span><span>Chat</span></button>
        <button type="button" aria-label="Findings" aria-current={selected && workView === "findings" ? "page" : undefined} disabled={!selected} onClick={() => setWorkView("findings")}><span aria-hidden="true"><ScanSearch size={21} strokeWidth={1.7} /></span><span>Findings</span></button>
        <button type="button" aria-label="Browser captures" aria-current={selected && workView === "browser" ? "page" : undefined} disabled={!selected} onClick={() => setWorkView("browser")}><span aria-hidden="true"><Globe size={21} strokeWidth={1.7} /></span><span>Browser</span></button>
      </WorkViewNavigation>
      <span className="work-icon-rail-spacer" />
      <div className="work-atmosphere" role="radiogroup" aria-label="Atmosphere">{(["local-time", "day", "dusk", "night"] as const).map((mode, index, stops) => <button key={mode} type="button" role="radio" aria-label={mode === "local-time" ? "Local time" : mode[0].toUpperCase() + mode.slice(1)} aria-checked={atmosphere === mode} tabIndex={atmosphere === mode ? 0 : -1} onClick={() => setAtmosphere(mode)} onKeyDown={event => {
        const next = event.key === "ArrowRight" || event.key === "ArrowDown" ? (index + 1) % stops.length : event.key === "ArrowLeft" || event.key === "ArrowUp" ? (index + stops.length - 1) % stops.length : event.key === "Home" ? 0 : event.key === "End" ? stops.length - 1 : -1;
        if (next < 0) return;
        event.preventDefault();
        setAtmosphere(stops[next]);
        event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>("button")[next]?.focus();
      }}><span aria-hidden="true">{mode === "local-time" ? <Clock3 size={17} strokeWidth={1.7} /> : mode === "day" ? <Sun size={17} strokeWidth={1.7} /> : mode === "dusk" ? <Sunset size={17} strokeWidth={1.7} /> : <Moon size={17} strokeWidth={1.7} />}</span><span>{mode === "local-time" ? "Local time" : mode}</span></button>)}</div>
      <button ref={detailsTrigger} type="button" aria-label="Work details" aria-controls="work-details-panel" aria-expanded={detailsOpen || reviewOpen} onClick={event => { if (reviewOpen) closeReview(); else if (detailsOpen) closeDetailsDrawer(); else { detailsReturn.current = event.currentTarget; setDetailsOpen(true); } }}><span aria-hidden="true"><PanelRight size={20} strokeWidth={1.7} /></span><span>Details</span></button>
      {!workDemo && <button type="button" aria-label="Connections" onClick={() => setSettingsOpen(true)}><span aria-hidden="true"><Settings size={20} strokeWidth={1.7} /></span><span>Connections</span></button>}
    </nav>
    <nav className="work-rail" id="work-list-panel" aria-label="Works" inert={!worksOpen}>
      <div className="work-brand"><img src={logo} alt="Decepticon" /><span>Local security workspace</span></div>
      <button className="work-drawer-close" type="button" aria-label="Close works" onClick={closeWorksDrawer}>×</button>
      <button className="work-new" type="button" disabled={busy} onClick={() => { newWork(); closeWorksDrawer(); }}><span aria-hidden="true">＋</span> New work</button>
      <div className="work-list-heading"><span>Works</span><button type="button" onClick={() => void refresh()} disabled={loading || busy} aria-label="Refresh works">↻</button></div>
      <div className="work-list" aria-busy={loading}>
        {loading && works.length === 0 ? <p className="work-list-note">Loading local works…</p> : works.length === 0 ? <p className="work-list-note">Your works will appear here after the first message.</p> : works.map(work =>
          <button key={work.id} type="button" disabled={busy} className={`work-list-item ${selectedId === work.id ? "selected" : ""}`} aria-current={selectedId === work.id ? "page" : undefined} onClick={() => { void selectWork(work.id); closeWorksDrawer(); }}>
            <span className="work-list-title">{work.title}</span><span className="work-list-state"><i className={`work-state-dot ${work.state}`} />{statusText[work.state]}</span>
          </button>)}
        {hasMore && <button className="work-more" type="button" disabled={loadingMore || loading} onClick={() => void loadMore()}>{loadingMore ? "Loading…" : "Load older works"}</button>}
      </div>
      <div className="work-rail-footer">{!workDemo && <button type="button" onClick={() => setSettingsOpen(true)}>Connections <span aria-hidden="true">↗</span></button>}{import.meta.env.DEV && <button ref={legacyButton} type="button" onClick={() => setLegacy(true)}>Open session preview <span aria-hidden="true">↗</span></button>}<small>{workDemo ? "Browser demo · session only" : "Private to this device"}</small></div>
    </nav>

    <main className="work-main" id="work-main">
      <WorkGlassUnderlay />
      <header className="work-topbar"><div><span className="work-kicker">DECEPTICON / WORKS</span><strong>{selected?.title ?? "New work"}</strong></div>{selected && <nav className="work-view-nav" aria-label="Work views"><button type="button" aria-current={workView === "conversation" ? "page" : undefined} onClick={() => setWorkView("conversation")}>Conversation</button><button type="button" aria-current={workView === "findings" ? "page" : undefined} onClick={() => setWorkView("findings")}>Findings</button><button type="button" aria-current={workView === "browser" ? "page" : undefined} onClick={() => setWorkView("browser")}>Browser</button></nav>}<button className="work-details-toggle" type="button" aria-controls="work-details-panel" aria-expanded={detailsOpen || reviewOpen} onClick={event => { if (reviewOpen) closeReview(); else if (detailsOpen) closeDetailsDrawer(); else { detailsReturn.current = event.currentTarget; setDetailsOpen(true); } }}>{detailsOpen || reviewOpen ? "Hide details" : "Work details"}</button><span className="work-local-label">{workDemo ? "DEMO DATA" : "LOCAL WORK"}</span></header>
      {workDemo && <div className="work-demo-banner" role="status">Browser preview. {activityPreview ? "Specialist activity below is synthetic visual data. " : ""}Preview works live only in this tab and are not sent to the native service.</div>}
      {error && <div className="work-alert" role="alert"><span>{error}</span><button type="button" onClick={() => setError("")}>Dismiss</button></div>}
      {selected ? (workView === "conversation" ? <section className="work-conversation" aria-label="Work conversation">
        <div className="work-thread-head"><div className="work-avatar-small"><AgentAvatar definition={coordinator} color="#e77968" size={52} label="Decepticon coordinator" still /></div><div><span className="work-kicker">WORK CONVERSATION</span><h1>{selected.title}</h1><p>{statusText[selected.state]}</p></div></div>
        <div className="work-messages" role="log" aria-live="polite" aria-relevant="additions text">
          {detailLoading ? <p className="work-thread-note">Opening saved first message…</p> : first ? <article className="work-message-user"><span>You · first message</span><p>{shown}</p>{first.content.length > 10_000 && <button type="button" onClick={() => setExpanded(value => !value)}>{expanded ? "Show less" : "Show full message"}</button>}</article> : <div className="work-thread-note">Could not display the saved first message. <button type="button" onClick={() => void selectWork(selected.id)}>Retry message</button></div>}
          {turns[0]?.assistant_content && <article className="work-message-assistant"><span>Decepticon</span><p>{turns[0].assistant_content}</p></article>}
          {turns.slice(1).map(turn => <div className="work-turn" key={turn.id}><article className="work-message-user"><span>You · saved message</span><p>{turn.user_content}</p></article>{turn.assistant_content && <article className="work-message-assistant"><span>Decepticon</span><p>{turn.assistant_content}</p></article>}</div>)}
          {reviewApproval?.publication_state === "approved" && reviewCandidate?.id === reviewApproval.candidate_id && <article className="work-event" aria-label="Approved work start"><span>Authorization approved</span><p>Scope candidate {reviewCandidate.version} · SHA-256 {reviewCandidate.sha256.slice(0, 12)}…</p>{canStart && <button className="work-detail-action" type="button" onClick={() => void beginRun()}>{run?.state === "ended" ? "Start another run in this work" : "Start work in isolated sandbox"}</button>}{startBusy && <p role="status">Submitting Start…</p>}{startMarker && !(startMarkerMatchesRun && run?.state === "ended") && <p role="status">Start {startStatus?.state ?? "outcome unknown"}. {startStatus?.state === "rejected" ? `Reason: ${startStatus.code}. Review authorization before retrying.` : "The saved run is being checked."}</p>}{startStatus?.state === "rejected" && <button className="work-detail-action" type="button" onClick={resetRejectedStart}>Review and retry</button>}{startStatus?.state === "unknown" && <button className="work-detail-action" type="button" onClick={openReview}>Inspect uncertain Start</button>}{startStatus?.state === "unknown" && reviewOpen && (!run || (run.state === "ended" && !startMarkerMatchesRun)) && <button className="work-detail-action" type="button" onClick={() => void reviewUnknownStart()}>Clear uncertain Start after review</button>}</article>}
          {startMarker && !reviewCandidate && <div className="work-event" role="status">A previous Start may have been received. Inspect this work before retrying.</div>}
          {runEvents.map(event => <RunObservation event={event} key={`run-${event.sequence}`} />)}
          {runHasMore && <button type="button" className="work-detail-action" disabled={runLoadingMore} onClick={() => void loadMoreRun()}>{runLoadingMore ? "Loading run history…" : "Load more run history"}</button>}
          {runError && <p className="work-thread-note" role="alert">Run history unavailable. {runError}</p>}
          {turns.some(turn => turn.state === "blocked") && <p className="work-thread-note">This interview reached a 64-turn or 2 MiB context limit, or its saved history needs repair. Your messages are preserved. Start a new work to continue.</p>}
          <div className="work-event"><span className="work-event-line" /><div><strong>Scope interview</strong><p>{turns.some(turn => turn.state === "blocked") ? "The saved scope conversation needs review before it can continue." : turns.some(turn => turn.state === "uncertain") ? "A model response is uncertain. Review this work before retrying." : turns.some(turn => turn.state === "running") ? "Decepticon is considering your scope." : turns.some(turn => turn.state === "pending") ? "Your message is saved. Configure a model if the response does not start." : "Continue the conversation to refine your scope. Approval is a separate action."}</p>{selected.state === "interviewing" && <button className="work-review-link" type="button" aria-controls="work-review-panel" aria-expanded={reviewOpen} onClick={openReview}>{reviewCandidate ? `Review scope candidate ${reviewCandidate.version}` : "Review scope"}<span aria-hidden="true"> ↗</span></button>}</div></div>
          <BrowserInstrumentCard selected={instruments} busy={instrumentBusy} available={connection?.profile?.browser_provider === "obscura"} preview={workDemo} activeRun={!!run} pendingStart={instrumentStartPending} onToggle={() => void toggleBrowser()} />
        </div>
      </section> : workView === "browser" ? <section className="work-findings" aria-label="Saved browser captures">
        <div className="work-findings-head"><span className="work-kicker">BROWSER / SAVED RUN</span><h1>Browser captures</h1><p>Images saved from this work’s isolated browser. Open a capture to inspect its pinned PNG. This view does not control or navigate the browser.</p></div>
        {runs.length > 0 && <nav aria-label="Saved browser runs" className="work-run-nav"><span>RUNS</span>{runs.map(item => <button type="button" key={item.intent_id} aria-pressed={displayRun?.intent_id === item.intent_id} onClick={() => void viewRun(item.intent_id === run?.intent_id ? null : item.intent_id)}>{item.created_at.slice(0, 16).replace("T", " ")} · {item.state.replace("_", " ")}</button>)}{runHistoryHasMore && <button type="button" onClick={() => void loadOlderRuns()}>Older runs</button>}</nav>}
        {runError && <p role="alert">Run history unavailable. {runError}</p>}
        {browserPreview && <div className="work-browser-frame work-browser-frame-demo"><div className="work-browser-frame-meta"><span>Saved capture · synthetic preview</span><time>Preview only</time></div><div className="work-browser-frame-placeholder"><span>Isolated browser capture</span><strong>decepticon / browser</strong><small>Sample pixels for layout QA. No sandbox was opened.</small></div></div>}
        {displayEvents.filter(event => event.data.type === "browser_frame").map(event => <BrowserFrameCard workId={selected.id} event={event} key={`browser-${event.sequence}`} />)}
        {!browserPreview && displayEvents.every(event => event.data.type !== "browser_frame") && <div className="work-results-empty"><strong>No saved browser captures in loaded history</strong><p>{displayHasMore ? "More saved events may contain captures." : "Screenshots from a selected Obscura browser will appear here after capture."}</p></div>}
        {displayHasMore && <button type="button" className="work-results-more" disabled={runLoadingMore} onClick={() => void loadMoreRun()}>{runLoadingMore ? "Loading…" : "Load more saved events"}</button>}
      </section> : <section className="work-findings" aria-label="Work findings">
        <div className="work-findings-head">
          <span className="work-kicker">SAVED RUN OBSERVATIONS</span>
          <h1>Findings and evidence</h1>
          <p>Choose a saved run to inspect its findings and evidence. An event alone does not establish verification; inspect its underlying evidence before relying on it.</p>
        </div>
        {runs.length > 0 && <nav aria-label="Saved runs" className="work-run-nav"><span>RUNS</span>{runs.map(item => <button type="button" key={item.intent_id} aria-pressed={displayRun?.intent_id === item.intent_id} onClick={() => void viewRun(item.intent_id === run?.intent_id ? null : item.intent_id)}>{item.created_at.slice(0, 16).replace("T", " ")} · {item.state.replace("_", " ")}</button>)}{runHistoryHasMore && <button type="button" onClick={() => void loadOlderRuns()}>Older runs</button>}</nav>}
        {detailLoading || (!runObserved && !runError) ? <p className="work-thread-note" role="status">Checking saved run…</p> : !runObserved ? <div className="work-results-empty" role="alert"><strong>Run history unavailable</strong><p>{runError}</p><button type="button" onClick={() => void readRun(selected.id, selection.current, 0, true)}>Retry run history</button></div> : !displayRun ? <div className="work-results-empty"><strong>{startMarker ? "Start outcome is being checked" : "No run started"}</strong><p>{startMarker ? "Decepticon is checking the saved Start request." : "Review the scope in conversation and start the authorized work to collect results."}</p><button type="button" onClick={() => setWorkView("conversation")}>Open conversation</button></div> : <>
          <div className="work-results-summary"><span>{resultEvents.length} result events in {displayEvents.length} loaded events</span><span>Run {displayRun.state.replace("_", " ")}</span></div>
          {resultEvents.length === 0 && <div className="work-results-empty"><strong>No finding or evidence records in loaded history</strong><p>{displayHasMore ? "More saved events may contain results. Load the next page to continue." : "This run has no finding or evidence events in the loaded history."}</p></div>}
          <div className="work-results-list">{resultEvents.map(event => <ResultCard workId={selected.id} event={event} key={`${selected.id}:result-${event.sequence}`} />)}</div>
          {displayHasMore && <button type="button" className="work-results-more" disabled={runLoadingMore} onClick={() => void loadMoreRun()}>{runLoadingMore ? "Loading…" : "Load more saved events"}</button>}
          {runError && <p className="work-thread-note" role="alert">Run history unavailable. {runError}</p>}
        </>}
      </section>) : <section className="work-welcome" aria-label="Start a work"><div className="work-avatar-hero"><AgentAvatar definition={coordinator} color="#e77968" size={148} label="Decepticon coordinator" /></div><span className="work-kicker">DECEPTICON · LOCAL WORKSPACE</span><h1>What are we looking into?</h1><p>Describe your authorized security work in your own words. The first message creates a work you can return to.</p></section>}
      {(!selected || workView === "conversation") && <div className="work-compose-zone"><form className="work-compose" onSubmit={event => { event.preventDefault(); void sendMessage(); }}><WorkGlassUnderlay /><label htmlFor="work-draft" className="sr-only">{selected ? "Message for this work" : "First message for a new work"}</label><textarea ref={composer} id="work-draft" value={draft} disabled={busy || intakeLocked} onChange={event => changeDraft(event.target.value)} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); void sendMessage(); } }} placeholder={selected ? "Add scope details for this work…" : "Describe the target, purpose, and any boundaries you already know…"} rows={3} /><button type="submit" disabled={busy || intakeLocked || !draft.trim() || (selected !== null && selected.state !== "interviewing") || turns.some(turn => turn.state !== "completed")} aria-label={selected ? "Send message to Decepticon" : "Create work from first message"}>{busy ? "…" : "↗"}</button></form><p className="work-compose-hint">{selected ? reviewApproval === undefined ? "Approval status is being checked or is unavailable. Reopen this work to retry." : reviewApproval ? "Scope intake is locked after an approval attempt. Review the authorization panel before continuing." : "Decepticon asks about scope after model setup. RoE approval remains a separate action." : "Sending saves a local work. It does not start scanning or approve a target."}</p>{notice && <p className="work-success" role="status">{notice}</p>}</div>}
    </main>

    <aside className={`work-details ${reviewOpen ? "review-open" : ""}`} id="work-details-panel" aria-label="Work details" tabIndex={-1} inert={!(detailsOpen || reviewOpen)}>
      <div className="work-details-head"><span className="work-kicker">CURRENT WORK</span><div className="work-details-title"><h2>{reviewOpen ? "Scope review" : selected ? "At a glance" : "Start with a message"}</h2>{reviewOpen && <button ref={reviewClose} type="button" aria-label="Close scope review" onClick={closeReview}>×</button>}</div><p>{reviewOpen ? "Compare the proposal with the conversation before any approval." : selected ? "Keep this work in view as its scope and activity develop." : "Each conversation begins with one local work."}</p></div>
      {selected && selected.state === "interviewing" && <section id="work-review-panel" className="work-review-panel" hidden={!reviewOpen} aria-label="Scope review panel"><RoeReviewCard key={selected.id} workId={selected.id} completedTurnId={completedTurnId} latestTurnSequence={latestTurnSequence} hasPendingTurn={turns.some(turn => turn.state !== "completed")} onCandidateChange={setReviewCandidate} onApprovalChange={setReviewApproval} previewOnly={workDemo} /></section>}
      <div hidden={reviewOpen} className="work-overview">
        {selected ? <><div className="work-detail-section"><span className="work-detail-label">State</span><strong className="work-detail-state"><i className={`work-state-dot ${selected.state}`} />{statusText[selected.state]}</strong><p>{workDemo ? "Synthetic browser conversation. No local directories or model calls were made." : selected.state === "provisioning" ? "The work is saved. Prepare its private local paths to continue." : selected.state === "needs_attention" ? "Its local paths need attention before intake can proceed." : turns.some(turn => turn.state === "uncertain" || turn.state === "blocked") ? "This interview needs review. Start a new work to continue while this record stays preserved." : turns.some(turn => turn.state === "pending") ? "The question is saved. Set a model in the launcher and restart the app if Decepticon does not respond." : "The local paths are ready for the scope interview."}</p>{selected.state !== "interviewing" && <button className="work-detail-action" type="button" disabled={busy} onClick={() => void prepare()}>{busy ? "Preparing…" : "Retry preparation"}</button>}</div><div className="work-detail-section"><span className="work-detail-label">Authorization</span><strong>{reviewStale ? "Needs revalidation after newer chat" : reviewApproval === undefined && !workDemo ? "Approval status unavailable or loading" : reviewApproval?.publication_state === "approved" && reviewCandidate?.id === reviewApproval.candidate_id ? "Scope approved" : reviewApproval ? `Publication ${reviewApproval.publication_state.replace("_", " ")}` : reviewCandidate ? workDemo ? `Visual candidate ${reviewCandidate.version}` : `Candidate ${reviewCandidate.version} · not approved` : "No candidate yet"}</strong><p>{reviewStale ? "The saved candidate predates the latest message. Prepare a new candidate from the current scope." : reviewApproval ? "Scope intake is locked. Inspect the saved authorization receipt before any run." : reviewCandidate ? workDemo ? "This candidate previews the layout only. The native service has not validated or approved it." : "A saved candidate is ready to inspect and approve." : "Chat with Decepticon, then inspect and correct the proposed scope."}</p>{selected.state === "interviewing" && <button className="work-detail-action" type="button" aria-controls="work-review-panel" aria-expanded={reviewOpen} onClick={openReview}>Review scope</button>}</div><div className="work-detail-section"><span className="work-detail-label">Run</span><strong>{run ? run.state.replace("_", " ") : !runObserved ? runError ? "History unavailable" : "Checking run" : startMarker ? "Start pending" : "Not started"}</strong><p>{run ? runEvents.length ? `${runEvents.length} saved observations` : "No run observations have been saved yet." : !runObserved ? runError ? "Reopen the work to retry run history." : "The saved run is being checked." : startMarker ? "The saved Start request is being checked." : "Execution requires reviewed scope and an isolated sandbox."}</p>{runError && <p role="alert">Run history unavailable. {runError}</p>}</div></> : <div className="work-detail-section"><span className="work-detail-label">How it starts</span><p>Write a first message in chat. Decepticon will save a separate work for it before any agent run.</p></div>}
        {selected && <BrowserInstrumentCard selected={instruments} busy={instrumentBusy} available={connection?.profile?.browser_provider === "obscura"} preview={workDemo} activeRun={!!run} pendingStart={instrumentStartPending} onToggle={() => void toggleBrowser()} />}
        <div className="work-details-footer">Decepticon OSS · Desktop preview</div>
      </div>
    </aside>
  </div>;
}
