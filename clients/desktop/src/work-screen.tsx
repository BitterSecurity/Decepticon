import { useEffect, useRef, useState } from "react";
import { AgentAvatar } from "./agent-avatar";
import { LegacyPreview } from "./app";
import { coordinator } from "./avatars";
import logo from "../../../assets/logo_banner.png";
import { createWork, getFirstMessage, getWork, listWorks, provisionWork, workDemo, type FirstMessage, type Work } from "./work-api";

const statusText: Record<Work["state"], string> = {
  provisioning: "Preparing work",
  interviewing: "Ready for scope intake",
  needs_attention: "Needs attention",
};

function failure(cause: unknown): string {
  return cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "Could not read the local work. Try again.";
}

export function App() {
  const [legacy, setLegacy] = useState(false);
  const [works, setWorks] = useState<Work[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [first, setFirst] = useState<FirstMessage | null>(null);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [expanded, setExpanded] = useState(false);
  const [notice, setNotice] = useState("");
  const composer = useRef<HTMLTextAreaElement>(null);
  const request = useRef<{ id: string; content: string } | null>(null);
  const selection = useRef(0);
  const selected = works.find(work => work.id === selectedId) ?? null;
  const draftKey = selectedId ?? "new";
  const draft = drafts[draftKey] ?? "";

  async function selectWork(id: string) {
    const generation = ++selection.current;
    setSelectedId(id);
    setFirst(null);
    setExpanded(false);
    setError("");
    setDetailLoading(true);
    try {
      const [work, message] = await Promise.all([getWork(id), getFirstMessage(id)]);
      if (generation !== selection.current) return;
      setWorks(current => current.map(item => item.id === id ? work : item));
      setFirst(message);
    } catch (cause) {
      if (generation === selection.current) setError(failure(cause));
    } finally {
      if (generation === selection.current) setDetailLoading(false);
    }
  }

  async function refresh(selectFirst = false) {
    setLoading(true);
    setError("");
    try {
      const page = await listWorks();
      setWorks(page);
      setHasMore(page.length === 100);
      if (selectFirst && page[0]) await selectWork(page[0].id);
      else if (selectedId && !page.some(work => work.id === selectedId)) {
        setSelectedId(null);
        setFirst(null);
      }
    } catch (cause) { setError(failure(cause)); }
    finally { setLoading(false); }
  }

  useEffect(() => { void refresh(true); }, []);

  async function loadMore() {
    if (loadingMore || !hasMore) return;
    setLoadingMore(true);
    setError("");
    try {
      const page = await listWorks(works.length);
      setWorks(current => [...current, ...page.filter(work => !current.some(item => item.id === work.id))]);
      setHasMore(page.length === 100);
    } catch (cause) { setError(failure(cause)); }
    finally { setLoadingMore(false); }
  }

  function newWork() {
    ++selection.current;
    setSelectedId(null);
    setFirst(null);
    setExpanded(false);
    setError("");
    setNotice("");
    request.current = null;
    requestAnimationFrame(() => composer.current?.focus());
  }

  function changeDraft(value: string) {
    setDrafts(current => ({ ...current, [draftKey]: value }));
    if (!selectedId && request.current?.content !== value) request.current = null;
  }

  async function sendFirst() {
    if (selectedId || busy || !draft.trim()) return;
    const content = draft;
    const requestId = request.current?.content === content ? request.current.id : crypto.randomUUID();
    request.current = { id: requestId, content };
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const created = await createWork(requestId, content);
      request.current = null;
      setDrafts(current => ({ ...current, new: "" }));
      setWorks(current => [created, ...current.filter(work => work.id !== created.id)]);
      await selectWork(created.id);
      try {
        const ready = await provisionWork(created.id);
        setWorks(current => current.map(work => work.id === ready.id ? ready : work));
        setNotice("Work saved and its local paths are ready.");
      } catch (cause) {
        setError(`Work was saved. ${failure(cause)} You can retry preparation here.`);
      }
    } catch (cause) { setError(`${failure(cause)} Retry this exact message to recover a work that may already be saved.`); }
    finally { setBusy(false); }
  }

  async function prepare() {
    if (!selectedId || busy) return;
    setBusy(true);
    setError("");
    try {
      const ready = await provisionWork(selectedId);
      setWorks(current => current.map(work => work.id === ready.id ? ready : work));
      setNotice("Local work paths are ready.");
    } catch (cause) { setError(failure(cause)); }
    finally { setBusy(false); }
  }

  if (legacy) return <><LegacyPreview /><button className="work-return" type="button" onClick={() => setLegacy(false)}>← Back to works</button></>;

  const shown = first?.content && first.content.length > 10_000 && !expanded ? `${first.content.slice(0, 10_000)}…` : first?.content;
  return <div className="work-shell">
    <nav className="work-rail" aria-label="Works">
      <div className="work-brand"><img src={logo} alt="Decepticon" /><span>Local security workspace</span></div>
      <button className="work-new" type="button" disabled={busy} onClick={newWork}><span aria-hidden="true">＋</span> New work</button>
      <div className="work-list-heading"><span>Works</span><button type="button" onClick={() => void refresh()} disabled={loading || busy} aria-label="Refresh works">↻</button></div>
      <div className="work-list" aria-busy={loading}>
        {loading && works.length === 0 ? <p className="work-list-note">Loading local works…</p> : works.length === 0 ? <p className="work-list-note">Your works will appear here after the first message.</p> : works.map(work =>
          <button key={work.id} type="button" disabled={busy} className={`work-list-item ${selectedId === work.id ? "selected" : ""}`} aria-current={selectedId === work.id ? "page" : undefined} onClick={() => void selectWork(work.id)}>
            <span className="work-list-title">{work.title}</span><span className="work-list-state"><i className={`work-state-dot ${work.state}`} />{statusText[work.state]}</span>
          </button>)}
        {hasMore && <button className="work-more" type="button" disabled={loadingMore || loading} onClick={() => void loadMore()}>{loadingMore ? "Loading…" : "Load older works"}</button>}
      </div>
      <div className="work-rail-footer"><button type="button" onClick={() => setLegacy(true)}>Open session preview <span aria-hidden="true">↗</span></button><small>{workDemo ? "Browser demo · session only" : "Private to this device"}</small></div>
    </nav>

    <main className="work-main" id="work-main">
      <header className="work-topbar"><div><span className="work-kicker">DECEPTICON / WORKS</span><strong>{selected?.title ?? "New work"}</strong></div><span className="work-local-label">{workDemo ? "DEMO DATA" : "LOCAL WORK"}</span></header>
      {workDemo && <div className="work-demo-banner" role="status">Browser preview. Preview works live only in this tab and are not sent to the native service.</div>}
      {error && <div className="work-alert" role="alert"><span>{error}</span><button type="button" onClick={() => setError("")}>Dismiss</button></div>}
      {selected ? <section className="work-conversation" aria-label="Work conversation">
        <div className="work-thread-head"><div className="work-avatar-small"><AgentAvatar definition={coordinator} color="#e77968" size={52} label="Decepticon coordinator" still /></div><div><span className="work-kicker">WORK CONVERSATION</span><h1>{selected.title}</h1><p>{statusText[selected.state]}</p></div></div>
        <div className="work-messages" role="log" aria-live="polite" aria-relevant="additions text">
          {detailLoading ? <p className="work-thread-note">Opening saved first message…</p> : first ? <article className="work-message-user"><span>You · first message</span><p>{shown}</p>{first.content.length > 10_000 && <button type="button" onClick={() => setExpanded(value => !value)}>{expanded ? "Show less" : "Show full message"}</button>}</article> : <div className="work-thread-note">Could not display the saved first message. <button type="button" onClick={() => void selectWork(selected.id)}>Retry message</button></div>}
          <div className="work-event"><span className="work-event-line" /><div><strong>Work saved</strong><p>The local work identity and first message are recorded. Scope intake will continue here when its agent connection is ready.</p></div></div>
        </div>
      </section> : <section className="work-welcome" aria-label="Start a work"><div className="work-avatar-hero"><AgentAvatar definition={coordinator} color="#e77968" size={148} label="Decepticon coordinator" /></div><span className="work-kicker">DECEPTICON · LOCAL WORKSPACE</span><h1>What are we looking into?</h1><p>Describe your authorized security work in your own words. The first message creates a work you can return to.</p></section>}
      <div className="work-compose-zone"><form className="work-compose" onSubmit={event => { event.preventDefault(); void sendFirst(); }}><label htmlFor="work-draft" className="sr-only">{selected ? "Draft for this work" : "First message for a new work"}</label><textarea ref={composer} id="work-draft" value={draft} disabled={busy} onChange={event => changeDraft(event.target.value)} onKeyDown={event => { if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); void sendFirst(); } }} placeholder={selected ? "Keep a note for this work…" : "Describe the target, purpose, and any boundaries you already know…"} rows={3} /><button type="submit" disabled={!!selected || busy || !draft.trim()} aria-label={selected ? "Further chat is not connected yet" : "Create work from first message"}>{busy ? "…" : "↗"}</button></form><p className="work-compose-hint">{selected ? "Your draft stays here while this window is open. Additional chat turns will be available with scope intake." : "Sending saves a local work. It does not start scanning or approve a target."}</p>{notice && <p className="work-success" role="status">{notice}</p>}</div>
    </main>

    <aside className="work-details" aria-label="Work details"><div className="work-details-head"><span className="work-kicker">CURRENT WORK</span><h2>{selected ? "At a glance" : "Start with a message"}</h2><p>{selected ? "Keep this work in view as its scope and activity develop." : "Each conversation begins with one local work."}</p></div>
      {selected ? <><div className="work-detail-section"><span className="work-detail-label">State</span><strong className="work-detail-state"><i className={`work-state-dot ${selected.state}`} />{statusText[selected.state]}</strong><p>{selected.state === "provisioning" ? "The work is saved. Prepare its private local paths to continue." : selected.state === "needs_attention" ? "Its local paths need attention before intake can proceed." : "The local paths are ready. Scope intake is the next step."}</p>{selected.state !== "interviewing" && <button className="work-detail-action" type="button" disabled={busy} onClick={() => void prepare()}>{busy ? "Preparing…" : "Retry preparation"}</button>}</div><div className="work-detail-section"><span className="work-detail-label">Authorization</span><strong>Not reviewed</strong><p>No rules of engagement have been approved for this work.</p></div><div className="work-detail-section"><span className="work-detail-label">Run</span><strong>Not started</strong><p>Execution requires reviewed scope and an isolated sandbox.</p></div></> : <div className="work-detail-section"><span className="work-detail-label">How it starts</span><p>Write a first message in chat. Decepticon will save a separate work for it before any agent run.</p></div>}
      <div className="work-details-footer">Decepticon OSS · Desktop preview</div>
    </aside>
  </div>;
}
