import { useEffect, useRef, useState } from "react";
import { AgentAvatar } from "./agent-avatar";
import { agents, coordinator } from "./avatars";
import logo from "../../../assets/logo_banner.png";
import { connectOwned, connection, disconnectOwned, nativeDesktop, sessions, transcript, type Connection, type Session, type Transcript } from "./quantum";

type View = "chat" | "sessions" | "findings" | "agents";
const views: { id: View; label: string; description: string }[] = [
  { id: "chat", label: "Chat", description: "Talk to Decepticon" },
  { id: "sessions", label: "Sessions", description: "Return to work" },
  { id: "findings", label: "Findings", description: "Review evidence" },
  { id: "agents", label: "Agents", description: "Meet the specialists" },
];

export function App() {
  const [view, setView] = useState<View>("chat");
  const [service, setService] = useState<Connection>({ state: "checking", detail: "Checking the local Rust service." });
  const [engagement, setEngagement] = useState("");
  const [namespace, setNamespace] = useState<"current" | "legacy">("current");
  const [rows, setRows] = useState<Session[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [conversation, setConversation] = useState<Transcript | null>(null);
  const [conversationError, setConversationError] = useState("");
  const [conversationLoading, setConversationLoading] = useState(false);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);
  const [draft, setDraft] = useState("");
  const [selectedAgent, setSelectedAgent] = useState(agents[0]?.id ?? "");
  const scopeGeneration = useRef(0);
  const disconnectPending = useRef<Promise<void>>(Promise.resolve());
  const connectPending = useRef<Promise<Connection> | null>(null);

  useEffect(() => { void connection().then(setService); }, []);
  useEffect(() => {
    if (!selected) { setConversation(null); setConversationError(""); setConversationLoading(false); return; }
    let cancelled = false;
    setConversation(null);
    setConversationError("");
    setConversationLoading(true);
    const workspace = namespace === "current" ? "/workspace" : `/workspace/${engagement.trim()}`;
    void transcript(selected, engagement.trim(), workspace).then(result => {
      if (!cancelled) setConversation(result);
    }).catch(cause => {
      if (!cancelled) setConversationError(cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "Could not read the local checkpoint.");
    }).finally(() => { if (!cancelled) setConversationLoading(false); });
    return () => { cancelled = true; };
  }, [selected, engagement, namespace]);
  function changeScope() {
    ++scopeGeneration.current;
    if (nativeDesktop()) {
      if (service.state === "authenticated" || connectPending.current) {
        const priorConnect = connectPending.current;
        disconnectPending.current = disconnectPending.current
          .then(() => priorConnect?.then(() => {}, () => {}))
          .then(() => disconnectOwned())
          .catch(() => {});
      }
      setService({ state: "unavailable", detail: "Start a scoped local Quantum process to read its sessions." });
    }
    setRows([]);
    setSelected(null);
    setError("");
    setLoading(false);
  }
  async function refresh() {
    const generation = ++scopeGeneration.current;
    setLoading(true);
    setError("");
    setRows([]);
    setSelected(null);
    try {
      const next = await sessions(engagement.trim(), namespace === "current" ? "/workspace" : `/workspace/${engagement.trim()}`);
      if (generation === scopeGeneration.current) { setRows(next); setView("sessions"); }
    } catch (cause) {
      if (generation === scopeGeneration.current) setError(cause instanceof Error ? cause.message : "Could not read local sessions.");
    } finally { if (generation === scopeGeneration.current) setLoading(false); }
  }

  async function connect() {
    const generation = ++scopeGeneration.current;
    setService({ state: "checking", detail: "Starting a scoped Rust Quantum process." });
    setError("");
    setRows([]);
    setSelected(null);
    try {
      await disconnectPending.current;
      if (generation !== scopeGeneration.current) return;
      const pending = connectOwned(engagement.trim(), namespace === "current" ? "/workspace" : `/workspace/${engagement.trim()}`);
      connectPending.current = pending;
      const next = await pending;
      if (connectPending.current === pending) connectPending.current = null;
      if (generation === scopeGeneration.current) setService(next);
    } catch (cause) {
      connectPending.current = null;
      if (generation === scopeGeneration.current) {
        setService({ state: "unavailable", detail: "The local Quantum process could not start." });
        setError(cause instanceof Error ? cause.message : "The local Quantum process could not start.");
      }
    }
  }

  const current = rows.find(row => row.threadId === selected);
  const activeAgent = agents.find(agent => agent.id === selectedAgent) ?? agents[0];
  return <div className="app-shell">
    <nav className="rail" aria-label="Main navigation">
      <div className="brand"><img src={logo} alt="Decepticon" /></div>
      <div className="nav-group"><span className="rail-kicker">WORKSPACE</span>
        {views.map(item => <button key={item.id} className={view === item.id ? "nav-item active" : "nav-item"} type="button" aria-current={view === item.id ? "page" : undefined} onClick={() => setView(item.id)}>
          <span className="nav-symbol" aria-hidden="true">{item.id === "chat" ? "◈" : item.id === "sessions" ? "◷" : item.id === "agents" ? "✳" : "◇"}</span><span><strong>{item.label}</strong><small>{item.description}</small></span>
        </button>)}
      </div>
      <div className="rail-footer"><span className={`status-light ${service.state}`} /><span><strong>Local runtime</strong><small>{service.state === "authenticated" ? "Signed process" : service.state === "available" ? "API responsive" : service.state === "checking" ? "Checking" : "Unavailable"}</small></span></div>
    </nav>
    <main className="main-panel">
      <header className="topbar"><div className="topbar-path">DECEPTICON <span>/</span> {view.toUpperCase()}</div><div className="topbar-meta">LOCAL WORKSPACE <span className="topbar-dot" /> PRIVATE TO THIS DEVICE</div></header>
      {view === "chat" && <section className="chat-view" aria-label="Decepticon chat">
        {selected ? <div className="transcript-view"><div className="transcript-heading"><AgentAvatar definition={coordinator} color="#e49a7c" size={58} label="Decepticon coordinator" /><div><span className="eyebrow">{service.state === "authenticated" ? "SIGNED LOCAL SESSION · NATIVE OWNERSHIP CHECKS PENDING" : "LOCAL CHECKPOINT · UNVERIFIED SERVICE"}</span><h1>{current?.assistantId ?? "Conversation"}</h1><small>{selected}</small></div></div>
          {conversationLoading && <p className="transcript-hint" role="status">Reading the local checkpoint…</p>}
          {conversationError && <p className="alert" role="alert">{conversationError}</p>}
          {conversation && <><div className="transcript-meta">{conversation.checkpointId ? `Checkpoint ${conversation.checkpointId}` : "No checkpoint ID"}{conversation.pendingNodes.length > 0 && <span>Next saved nodes: {conversation.pendingNodes.join(", ")}</span>}</div>{conversation.truncated && <p className="transcript-hint">Some checkpoint messages were shortened or omitted for display.</p>}{conversation.messages.length === 0 ? <p className="transcript-hint">This checkpoint has no conversation text.</p> : <div className="message-list">{conversation.messages.map((message, index) => <div className={`message ${message.role}`} key={`${index}-${message.role}`}><span>{message.role === "human" ? "You" : "Decepticon"}</span><p>{message.text}</p></div>)}</div>}</>}
        </div> : <div className="chat-intro"><div className="avatar-halo"><AgentAvatar definition={coordinator} color="#e49a7c" size={164} label="Decepticon coordinator" /></div><span className="eyebrow">YOUR SECURITY COMPANION</span><h1>What are we looking into?</h1><p>Start with a question, an authorized target, or a session you want to continue. Decepticon will keep the work and evidence together.</p></div>}
        {!selected && <div className="chat-spacer" />}
        <div className="composer-wrap"><label className="composer" htmlFor="chat-draft"><textarea id="chat-draft" value={draft} onChange={event => setDraft(event.target.value)} placeholder="Ask Decepticon about your authorized work…" rows={2} /><button type="button" disabled aria-label="Send message">↗</button></label><p className="composer-note">Messages become available after an owned local session is connected. This draft is not sent.</p></div>
      </section>}
      {view === "sessions" && <section className="content-view" aria-label="Sessions"><div className="section-heading"><span className="eyebrow">CONTINUE THE THREAD</span><h1>Sessions</h1><p>{service.state === "authenticated" ? "Read signed session pages from the local process started for this engagement. Native file and port ownership checks are pending." : "Read existing Rust Quantum sessions for one engagement. These records are unverified server metadata until the desktop owns the service."}</p></div>
        {error && <p className="alert" role="alert">{error}</p>}
        {rows.length === 0 && !loading ? <div className="empty-state"><span className="empty-symbol">◷</span><h2>No sessions loaded</h2><p>Enter an engagement in the workbench, then read its local session history.</p></div> : <div className="session-list">{rows.map(row => <button key={row.threadId} type="button" className={selected === row.threadId ? "session-row selected" : "session-row"} onClick={() => { setSelected(row.threadId); setView("chat"); }}><span><strong>{row.assistantId}</strong><small>{row.threadId}</small></span><span className="session-time">{row.status}<small>{new Date(row.updatedAt).toLocaleString()}</small></span></button>)}</div>}
      </section>}
      {view === "findings" && <section className="content-view" aria-label="Findings"><div className="section-heading"><span className="eyebrow">EVIDENCE FIRST</span><h1>Findings</h1><p>Verified and suspected findings will retain their source revision, scope and reviewer. No provider finding is connected yet.</p></div><div className="empty-state"><span className="empty-symbol">◇</span><h2>No findings loaded</h2><p>Finding data will come from the selected local Decepticon session, with its evidence and verification state.</p></div></section>}
      {view === "agents" && <section className="content-view agents-view" aria-label="Agents"><div className="section-heading"><span className="eyebrow">THE SPECIALIST TEAM</span><h1>Meet the agents</h1><p>{agents.length} specialists from the current Rust Quantum role roster. Pick one to see its glass avatar and area of work.</p></div><div className="agent-layout"><div className="agent-grid">{agents.map(agent => <button key={agent.id} type="button" className={activeAgent?.id === agent.id ? "agent-card selected" : "agent-card"} onClick={() => setSelectedAgent(agent.id)} aria-pressed={activeAgent?.id === agent.id}><AgentAvatar definition={agent.definition} color={agent.color} size={70} label="" still /><span>{agent.label}</span></button>)}</div>{activeAgent && <div className="agent-detail"><div className="agent-detail-avatar"><AgentAvatar definition={activeAgent.definition} color={activeAgent.color} size={180} label={`${activeAgent.label} avatar`} /></div><span className="eyebrow">QUANTUM SPECIALIST</span><h2>{activeAgent.label}</h2><p>{activeAgent.description}</p><small>Avatar preview only. Agent activity appears here after a local run is connected.</small></div>}</div></section>}
    </main>
    <aside className="workbench" aria-label="Local workbench"><div className="workbench-head"><span className="eyebrow">WORKBENCH</span><h2>Local service</h2><p className="service-detail">{service.detail}</p><button type="button" className="quiet-button" onClick={() => { setService({ state: "checking", detail: "Checking the local Rust service." }); void connection().then(setService); }}>Check again</button></div>
      <form className="scope-form" onSubmit={event => { event.preventDefault(); void refresh(); }}><h3>Session scope</h3><label htmlFor="engagement">Engagement</label><input id="engagement" value={engagement} onChange={event => { changeScope(); setEngagement(event.target.value); }} placeholder="local-review" autoComplete="off" /><label htmlFor="namespace">Runtime workspace</label><select id="namespace" value={namespace} onChange={event => { changeScope(); setNamespace(event.target.value as "current" | "legacy"); }}><option value="current">Current · /workspace</option><option value="legacy">Legacy · /workspace/engagement</option></select>{nativeDesktop() && <button className="quiet-button" type="button" disabled={!engagement.trim() || service.state === "checking"} onClick={() => void connect()}>Start local process</button>}<button className="primary-button" disabled={loading || (service.state !== "available" && service.state !== "authenticated")} type="submit">{loading ? "Reading…" : "Read sessions"}</button><p>Reading does not start a run or grant execution.</p></form>
      <div className="workbench-section"><span className="eyebrow">SELECTED SESSION</span>{current ? <><h3>{current.assistantId}</h3><p className="mono">{current.threadId}</p><div className="state-pill">{current.status}</div><p>{conversation ? `${conversation.messages.length} conversation messages in the saved checkpoint.` : "Select a session to read its saved conversation."} Run controls require a verified local service binding.</p><button type="button" className="quiet-button" onClick={() => setView("chat")}>Open conversation</button></> : <p>Choose a session to inspect its state and evidence.</p>}</div>
      <div className="workbench-bottom">Decepticon OSS <span>·</span> Local preview</div>
    </aside>
  </div>;
}
