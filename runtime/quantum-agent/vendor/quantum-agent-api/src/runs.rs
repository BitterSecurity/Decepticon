//! Runs: creation (with multitask strategies), the worker that executes queued runs one at a
//! time per thread, cancellation, the run's event log that streams and joins read, and the
//! per-thread event hub behind `/threads/{id}/stream`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quantum_agent::errors::Fail;
use quantum_agent::pregel::{Event, Input, RunCommand, RunOpts};
use quantum_agent::stream::StreamCfg;
use quantum_agent::types::{CheckpointEvent, Durability, StreamMode, TaskEvent, TaskResultEvent};
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, watch};

use crate::error::{ApiError, ApiResult};
use crate::jsonfmt::{ckpt_ref, interrupt_output_json, lc, thread_interrupts};
use crate::meta::{DbResult, During};
use crate::model::{Run, RunStatus, Thread, ThreadStatus, new_id, now};
use crate::registry::CompileOverrides;
use crate::state::App;

/// One streamed event: its id (`<ms>-<seq>`, increasing), SSE event name and JSON data.
#[derive(Debug)]
pub struct SseEvent {
    pub id: String,
    pub event: String,
    pub data: Value,
    /// A client can resume after it (`Last-Event-ID`): a `stream_resumable` run's events and
    /// completion, and state updates. Thread streams frame only these with their id, as
    /// upstream's production server frames only what it keeps in a Redis stream.
    pub resumable: bool,
}

/// An event on a thread's hub: a run's event (with its run id), a run's completion, or a state
/// update.
#[derive(Debug)]
pub struct ThreadEvent {
    pub ev: Arc<SseEvent>,
    pub run_id: Option<String>,
}

/// Strictly increasing `<ms>-<seq>` event ids (the reference's stream ids), so a resume replays
/// exactly the events after its cursor.
#[derive(Default)]
pub struct EventIds {
    last: Mutex<(i64, i64)>,
}

impl EventIds {
    pub fn next(&self) -> String {
        let ms = chrono::Utc::now().timestamp_millis();
        let mut g = self.last.lock().unwrap();
        *g = if ms > g.0 { (ms, 0) } else { (g.0, g.1 + 1) };
        format!("{}-{}", g.0, g.1)
    }

    /// Ids handed out from now on sort after `id` (an event another instance logged).
    pub fn observe(&self, id: &str) {
        if let Some((ms, seq)) = id_key(id).filter(|k| k.0 >= 0) {
            let mut g = self.last.lock().unwrap();
            if (ms, seq) > *g {
                *g = (ms, seq);
            }
        }
    }
}

/// The order of an event id.
pub fn id_key(id: &str) -> Option<(i64, i64)> {
    let (ms, seq) = id.split_once('-').unwrap_or((id, ""));
    Some((ms.parse().ok()?, seq.parse().unwrap_or(-1)))
}

/// Before every event: where a resume from the start replays from.
pub const START: (i64, i64) = (-1, -1);

/// Parse a compatible `Last-Event-ID` into an [`id_key`]:
/// `-` is [`START`]; an integer (an i64: a sign, leading zeros) is `START` when negative, else
/// the start of that millisecond; `<ms>-*` too; an id with `-` or after `(` is read by Redis as
/// an exclusive start, anything else as an inclusive one (`redis_id`). A resume replays the
/// events after the key; past an i64 a part sorts after every event. `None` when Redis cannot
/// read it: upstream's core ends the stream with an `error` event.
pub fn resume_key(v: &str) -> Option<(i64, i64)> {
    if v == "-" {
        return Some(START);
    }
    if let Ok(n) = v.parse::<i64>() {
        return Some(if n < 0 { START } else { (n, -1) });
    }
    let key = |n: u64| n.min(i64::MAX as u64) as i64;
    if let Some(ms) = v.strip_suffix("-*") {
        return redis_id(ms, false).map(|(ms, _)| (key(ms), -1));
    }
    match v.strip_prefix('(') {
        Some(id) => redis_id(id, true).map(|(ms, seq)| (key(ms), key(seq))),
        None if v.contains('-') => redis_id(v, true).map(|(ms, seq)| (key(ms), key(seq))),
        // the event at the id itself is replayed too
        None => redis_id(v, false).map(|(ms, seq)| match seq.checked_sub(1) {
            Some(before) => (key(ms), key(before)),
            None => (key(ms), -1),
        }),
    }
}

/// How Redis reads a stream id (`streamGenericParseIDOrReply`): at most 127 bytes; `-` and `+`
/// the least and greatest ids unless `strict` (an exclusive bound); else `<ms>` or `<ms>-<seq>`
/// (split at the first `-`, `<seq>` 0 when absent), each part read by `string2ull`
/// ([`redis_u64`]).
fn redis_id(id: &str, strict: bool) -> Option<(u64, u64)> {
    if id.len() > 127 {
        return None;
    }
    match (strict, id) {
        (true, "-" | "+") => None,
        (false, "-") => Some((0, 0)),
        (false, "+") => Some((u64::MAX, u64::MAX)),
        _ => match id.split_once('-') {
            None => Some((redis_u64(id)?, 0)),
            Some((ms, seq)) => Some((redis_u64(ms)?, redis_u64(seq)?)),
        },
    }
}

/// Redis's `string2ull`: a plain integer within an i64 (a negative one is refused), else the
/// whole part as `strtoull` reads it: leading spaces, then `+` or a `-` that wraps around, then
/// digits.
fn redis_u64(s: &str) -> Option<u64> {
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    let plain = s == "0" || (!unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit()) && !unsigned.starts_with('0'));
    if plain && let Ok(n) = s.parse::<i64>() {
        return u64::try_from(n).ok();
    }
    let t = s.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    let (negative, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = digits.parse::<u64>().ok()?;
    Some(if negative { n.wrapping_neg() } else { n })
}

/// Aegra's `_REPLAY_MAX_EVENTS`.
pub(crate) const REPLAY_MAX_EVENTS: usize = 10_000;

/// Per-thread broadcast of events to `/threads/{id}/stream` subscribers. A thread's hub lives
/// while it has subscribers.
#[derive(Default)]
pub struct ThreadHubs {
    hubs: Mutex<HashMap<String, Hub>>,
    kept: Option<Mutex<KeptEvents>>,
}

struct Hub {
    tx: broadcast::Sender<Arc<ThreadEvent>>,
    /// How far this instance's streams of the thread read the shared log.
    cursor: Option<crate::cluster::Cursor>,
}

impl Hub {
    fn needs_cursor(&self) -> bool {
        self.tx.receiver_count() == 0 || self.cursor.is_none()
    }
}

/// A subscription to a thread's hub; the hub goes with its last subscription.
pub struct ThreadSubscription {
    rx: Option<broadcast::Receiver<Arc<ThreadEvent>>>,
    hubs: Arc<ThreadHubs>,
    thread_id: String,
}

impl std::ops::Deref for ThreadSubscription {
    type Target = broadcast::Receiver<Arc<ThreadEvent>>;
    fn deref(&self) -> &Self::Target {
        self.rx.as_ref().expect("taken only on drop")
    }
}

impl std::ops::DerefMut for ThreadSubscription {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.rx.as_mut().expect("taken only on drop")
    }
}

impl Drop for ThreadSubscription {
    fn drop(&mut self) {
        self.rx = None;
        let mut g = self.hubs.hubs.lock().unwrap();
        if g.get(&self.thread_id).is_some_and(|h| h.tx.receiver_count() == 0) {
            g.remove(&self.thread_id);
        }
    }
}

struct KeptEvents {
    ttl: Duration,
    threads: HashMap<String, (Vec<Arc<SseEvent>>, std::time::Instant)>,
    swept: std::time::Instant,
}

impl KeptEvents {
    fn keep(&mut self, thread_id: &str, ev: Arc<SseEvent>) {
        let now = std::time::Instant::now();
        if now.duration_since(self.swept) > Duration::from_secs(1) {
            self.threads.retain(|_, (_, until)| *until > now);
            self.swept = now;
        }
        let (evs, until) = self.threads.entry(thread_id.into()).or_insert_with(|| (Vec::new(), now));
        evs.push(ev);
        if evs.len() > REPLAY_MAX_EVENTS {
            evs.drain(..evs.len() - REPLAY_MAX_EVENTS);
        }
        *until = now + self.ttl;
    }
}

impl ThreadHubs {
    fn keeping(ttl: Duration) -> Self {
        let kept = KeptEvents { ttl, threads: HashMap::new(), swept: std::time::Instant::now() };
        ThreadHubs { hubs: Mutex::default(), kept: Some(Mutex::new(kept)) }
    }

    pub fn kept(&self, thread_id: &str) -> Vec<Arc<SseEvent>> {
        let Some(kept) = &self.kept else { return Vec::new() };
        match kept.lock().unwrap().threads.get(thread_id) {
            Some((evs, until)) if *until > std::time::Instant::now() => evs.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether a subscription to a thread followed through the shared log must start at the
    /// log's head (no stream of it here yet).
    fn needs_cursor(&self, thread_id: &str) -> bool {
        self.hubs.lock().unwrap().get(thread_id).is_none_or(Hub::needs_cursor)
    }

    /// A subscription to the thread; with `follow`, its streams follow the shared log from
    /// `head` when they start, and `None` if that is needed without a `head`.
    fn subscribe(self: &Arc<Self>, thread_id: &str, follow: bool, head: Option<i64>) -> Option<ThreadSubscription> {
        let mut g = self.hubs.lock().unwrap();
        let start = match g.get(thread_id) {
            Some(h) if !(follow && h.needs_cursor()) => None,
            _ if follow => Some(crate::cluster::Cursor::after(head?)),
            _ => None,
        };
        let hub = g.entry(thread_id.into()).or_insert_with(|| Hub { tx: broadcast::channel(4096).0, cursor: None });
        if start.is_some() {
            hub.cursor = start;
        }
        Some(ThreadSubscription { rx: Some(hub.tx.subscribe()), hubs: self.clone(), thread_id: thread_id.into() })
    }

    pub fn has_subscribers(&self, thread_id: &str) -> bool {
        self.hubs.lock().unwrap().get(thread_id).is_some_and(|h| h.tx.receiver_count() > 0)
    }

    /// The threads with subscribers.
    fn subscribed(&self) -> Vec<String> {
        self.hubs.lock().unwrap().iter().filter(|(_, h)| h.tx.receiver_count() > 0).map(|(id, _)| id.clone()).collect()
    }

    fn cursor(&self, thread_id: &str) -> Option<crate::cluster::Cursor> {
        self.hubs.lock().unwrap().get(thread_id).and_then(|h| h.cursor.clone())
    }

    fn set_cursor(&self, thread_id: &str, cursor: crate::cluster::Cursor) {
        if let Some(h) = self.hubs.lock().unwrap().get_mut(thread_id) {
            h.cursor = Some(cursor);
        }
    }

    pub fn publish(&self, thread_id: &str, ev: ThreadEvent) {
        if let Some(kept) = &self.kept
            && ev.ev.resumable
        {
            kept.lock().unwrap().keep(thread_id, ev.ev.clone());
        }
        if let Some(h) = self.hubs.lock().unwrap().get(thread_id) {
            let _ = h.tx.send(Arc::new(ev));
        }
    }
}

/// A request to stop a run: `interrupt` (keep what it saved) or `rollback`, and why.
#[derive(Clone, Debug)]
pub struct CancelRequest {
    pub action: String,
    pub reason: String,
}

/// The live side of a run: its event log and result, readable while it runs and after.
pub struct RunHandle {
    pub run_id: String,
    pub thread_id: String,
    /// `stream_resumable`: the log is kept for `Last-Event-ID` replays after the run ends.
    pub resumable: bool,
    /// The events shown so far; with a shared log, as it logged them (their ids its own).
    events: Arc<Mutex<Vec<Arc<SseEvent>>>>,
    /// Events pushed so far. With a shared log some are not shown yet.
    pushed: Mutex<usize>,
    /// (events shown, finished). With a shared log an event is shown (to this instance's run
    /// streams) once the log has it, in order: a client never holds an event a replay lacks (an
    /// instance killed before its log writer wrote an event it streamed left the client one event
    /// ahead of the log — soak90-enc-final rs-915d69adcb).
    progress: Arc<watch::Sender<(usize, bool)>>,
    /// The log gave an event up (or the handle was released): nothing more is shown.
    stalled: Arc<std::sync::atomic::AtomicBool>,
    output: Mutex<Option<Value>>,
    /// The output as JSON text once the run finished and no live stream reads it (a finished
    /// run's handle is kept for joins for a while; the parsed value took ~10x the text).
    output_text: Mutex<Option<Box<str>>>,
    last_values: Mutex<Option<Value>>,
    cancel: watch::Sender<Option<CancelRequest>>,
    /// The handle was [`released`](Self::release): its run ends elsewhere (another instance,
    /// another attempt), not here.
    released: std::sync::atomic::AtomicBool,
    ids: Arc<EventIds>,
    hubs: Arc<ThreadHubs>,
    cluster: Option<Arc<dyn crate::cluster::Cluster>>,
    /// The shared log's notices from before the run was stored, for the first waiter of a run
    /// this API-only instance created (a worker executes it): its end cannot have been missed.
    early: Mutex<Option<tokio::sync::broadcast::Receiver<crate::cluster::Notice>>>,
}

impl RunHandle {
    pub(crate) fn push(&self, event: String, data: Value) {
        use std::sync::atomic::Ordering::SeqCst;
        let ev = Arc::new(SseEvent { id: self.ids.next(), event, data, resumable: self.resumable });
        let mut pushed = self.pushed.lock().unwrap();
        *pushed += 1;
        let Some(c) = &self.cluster else {
            let n = {
                let mut g = self.events.lock().unwrap();
                g.push(ev.clone());
                g.len()
            };
            drop(pushed);
            self.hubs.publish(&self.thread_id, ThreadEvent { ev, run_id: Some(self.run_id.clone()) });
            self.progress.send_modify(|p| p.0 = p.0.max(n));
            return;
        };
        let (events, progress, stalled) = (self.events.clone(), self.progress.clone(), self.stalled.clone());
        let show = crate::cluster::Written::new(move |logged| match logged {
            Some(ev) if !stalled.load(SeqCst) => {
                let n = {
                    let mut g = events.lock().unwrap();
                    g.push(ev);
                    g.len()
                };
                progress.send_modify(|p| p.0 = p.0.max(n));
            }
            // the log lost it: neither it nor later events are shown; streams end at the run's end
            _ => {
                stalled.store(true, SeqCst);
                progress.send_modify(|_| {});
            }
        });
        // `pushed` stays locked through `append`: the log takes pushes in order
        c.append(&self.run_id, &self.thread_id, ev, self.resumable, Some(show));
    }

    /// Whether a stream at index `idx` of a finished run has nothing more to wait for: all
    /// pushed events shown, or the rest never will be.
    fn settled(&self, idx: usize) -> bool {
        self.stalled.load(std::sync::atomic::Ordering::SeqCst) || idx >= *self.pushed.lock().unwrap()
    }

    fn finish(&self, output: Value) {
        if let Some(c) = &self.cluster {
            c.finish(&self.run_id, &self.thread_id, output.clone(), self.resumable);
        }
        *self.output.lock().unwrap() = Some(output);
        // the output was made from the last values: only the output is read from here on
        *self.last_values.lock().unwrap() = None;
        self.progress.send_modify(|p| p.1 = true);
    }

    /// What a finished run's handle keeps while it stays joinable: its output as JSON text, no
    /// event log unless the run is resumable.
    fn compact(&self) {
        if !self.resumable {
            let mut g = self.events.lock().unwrap();
            g.clear();
            g.shrink_to_fit();
        }
        if let Some(v) = self.output.lock().unwrap().take() {
            *self.output_text.lock().unwrap() = Some(v.to_string().into_boxed_str());
        }
        *self.last_values.lock().unwrap() = None;
    }

    fn output(&self) -> Value {
        if let Some(v) = self.output.lock().unwrap().clone() {
            return v;
        }
        self.output_text.lock().unwrap().as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null)
    }

    /// End a handle whose run another instance (or a later process) will execute: local
    /// waiters stop, nothing is recorded as the run's output. A waiter that is still served
    /// (`/wait`, `/join`: [`Self::released`]) follows the run to where it ends.
    pub(crate) fn release(&self) {
        self.released.store(true, std::sync::atomic::Ordering::SeqCst);
        self.stalled.store(true, std::sync::atomic::Ordering::SeqCst);
        *self.output.lock().unwrap() = Some(Value::Null);
        self.progress.send_modify(|p| p.1 = true);
    }

    /// The notices subscribed to before the run was stored, once ([`Self::early`]).
    pub(crate) fn take_early(&self) -> Option<tokio::sync::broadcast::Receiver<crate::cluster::Notice>> {
        self.early.lock().unwrap().take()
    }

    /// Whether the run was handed off rather than finished here: its output is not this
    /// handle's.
    pub fn released(&self) -> bool {
        self.released.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn is_done(&self) -> bool {
        self.progress.borrow().1
    }

    /// Ask the run to stop (the first request wins).
    pub fn request_cancel(&self, action: &str, reason: &str) {
        self.cancel.send_if_modified(|c| {
            if c.is_some() {
                return false;
            }
            *c = Some(CancelRequest { action: action.into(), reason: reason.into() });
            true
        });
    }

    async fn cancelled(&self) -> CancelRequest {
        let mut rx = self.cancel.subscribe();
        loop {
            if let Some(a) = rx.borrow_and_update().clone() {
                return a;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// The run's result once it finished (`/join`, `/wait`).
    pub async fn wait_output(&self) -> Value {
        let mut rx = self.progress.subscribe();
        let _ = rx.wait_for(|p| p.1).await;
        self.output()
    }

    /// Number of events logged so far.
    pub fn len(&self) -> usize {
        self.progress.borrow().0
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The index of the first logged event after `after` ([`resume_key`]).
    pub fn index_after(&self, after: (i64, i64)) -> usize {
        let g = self.events.lock().unwrap();
        g.iter().position(|e| id_key(&e.id).is_some_and(|k| k > after)).unwrap_or(g.len())
    }

    /// Logged events after `after` (thread stream replays).
    pub fn events_after(&self, after: (i64, i64)) -> Vec<Arc<SseEvent>> {
        let from = self.index_after(after);
        let shown = self.len();
        self.events.lock().unwrap().get(from..shown.max(from)).map(<[_]>::to_vec).unwrap_or_default()
    }

    /// The events from index `from` on, until the run ends.
    pub fn subscribe(self: &Arc<Self>, from: usize) -> impl futures::Stream<Item = Arc<SseEvent>> + Send + 'static {
        let rx = self.progress.subscribe();
        futures::stream::unfold((self.clone(), from, rx, Vec::<Arc<SseEvent>>::new()), |(h, mut idx, mut rx, mut buf)| async move {
            loop {
                if let Some(ev) = buf.pop() {
                    return Some((ev, (h, idx, rx, buf)));
                }
                let (n, done) = *rx.borrow_and_update();
                if idx < n {
                    let g = h.events.lock().unwrap();
                    // a log already dropped (finished, not resumable): nothing more to read
                    let slice = g.get(idx..n)?;
                    buf = slice.iter().rev().cloned().collect();
                    idx = n;
                    continue;
                }
                if done && h.settled(idx) {
                    return None;
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        })
    }

    fn last_values(&self) -> Option<Value> {
        self.last_values.lock().unwrap().clone()
    }

    fn set_last_values(&self, v: Value) {
        *self.last_values.lock().unwrap() = Some(v);
    }
}

/// Live runs, the per-thread locks that keep one run active per thread, and the thread hubs.
#[derive(Default)]
pub struct RunManager {
    handles: Mutex<HashMap<String, Arc<RunHandle>>>,
    thread_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub hubs: Arc<ThreadHubs>,
    pub ids: Arc<EventIds>,
    /// Shared log and notifications across instances (Postgres).
    pub cluster: Option<Arc<dyn crate::cluster::Cluster>>,
    work: InFlight,
    webhook_calls_since: Mutex<HashMap<String, std::time::Instant>>,
    /// Thread streams starting at their mark, by its token ([`subscribe_thread`](Self::subscribe_thread)).
    starting: Mutex<HashMap<u64, Starting>>,
    marks: std::sync::atomic::AtomicU64,
}

/// A thread stream waiting for its mark: the log's head the mark carried once it was sent.
struct Starting {
    thread_id: String,
    head: Option<i64>,
    tx: tokio::sync::oneshot::Sender<ThreadSubscription>,
}

/// How long a thread stream waits for its mark before it starts at the mark's head.
const MARK_WAIT: Duration = Duration::from_secs(5);

/// Upstream's queue keeps its `WORKERS` and `WEBHOOKS` and awaits both at shutdown.
#[derive(Clone, Default)]
struct InFlight(Arc<tokio::sync::watch::Sender<usize>>);

struct Landed(Arc<tokio::sync::watch::Sender<usize>>);

impl Drop for Landed {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

impl InFlight {
    fn track<F: std::future::Future>(&self, f: F) -> impl std::future::Future<Output = F::Output> + use<F> {
        self.0.send_modify(|n| *n += 1);
        let landed = Landed(self.0.clone());
        async move {
            let _landed = landed;
            f.await
        }
    }
}

impl RunManager {
    /// `resumable_retention`: how long a thread's resumable events stay replayable when no
    /// shared log keeps them.
    pub fn new(cluster: Option<Arc<dyn crate::cluster::Cluster>>, resumable_retention: Duration) -> Self {
        let hubs = match cluster {
            Some(_) => ThreadHubs::default(),
            None => ThreadHubs::keeping(resumable_retention),
        };
        RunManager { cluster, hubs: Arc::new(hubs), ..Default::default() }
    }

    pub fn handle(&self, run_id: &str) -> Option<Arc<RunHandle>> {
        self.handles.lock().unwrap().get(run_id).cloned()
    }

    fn holds(&self, run_id: &str) -> bool {
        self.handles.lock().unwrap().contains_key(run_id)
    }

    #[cfg(test)]
    pub(crate) fn new_handle(&self, run_id: &str, thread_id: &str, resumable: bool) -> Arc<RunHandle> {
        self.new_handle_after(run_id, thread_id, resumable, Vec::new())
    }

    /// A handle whose log starts with `logged`: the events earlier attempts of the run (on
    /// other instances) put in the shared log, so a replay this handle serves has them too.
    fn new_handle_after(&self, run_id: &str, thread_id: &str, resumable: bool, logged: Vec<Arc<SseEvent>>) -> Arc<RunHandle> {
        if let Some(last) = logged.last() {
            self.ids.observe(&last.id);
        }
        let n = logged.len();
        let h = Arc::new(RunHandle {
            run_id: run_id.into(),
            thread_id: thread_id.into(),
            resumable,
            events: Arc::new(Mutex::new(logged)),
            pushed: Mutex::new(n),
            progress: Arc::new(watch::channel((n, false)).0),
            stalled: Default::default(),
            output: Mutex::new(None),
            output_text: Mutex::new(None),
            last_values: Mutex::new(None),
            cancel: watch::channel(None).0,
            released: Default::default(),
            ids: self.ids.clone(),
            hubs: self.hubs.clone(),
            cluster: self.cluster.clone(),
            early: Mutex::new(None),
        });
        self.handles.lock().unwrap().insert(run_id.into(), h.clone());
        h
    }

    /// Handles of a thread's runs (thread stream replays).
    pub fn thread_handles(&self, thread_id: &str) -> Vec<Arc<RunHandle>> {
        self.handles.lock().unwrap().values().filter(|h| h.thread_id == thread_id).cloned().collect()
    }

    /// Until every executing run has ended and its webhook call is done.
    pub async fn settled(&self) {
        let _ = self.work.0.subscribe().wait_for(|n| *n == 0).await;
    }

    /// Handles of runs still executing.
    pub fn active(&self) -> Vec<Arc<RunHandle>> {
        self.handles.lock().unwrap().values().filter(|h| !h.is_done()).cloned().collect()
    }

    fn thread_lock(&self, thread_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.thread_locks.lock().unwrap().entry(thread_id.into()).or_default().clone()
    }

    /// Drop a thread's lock once no run holds or waits for it (they would otherwise pile up,
    /// one per thread ever run).
    fn prune_thread_lock(&self, thread_id: &str) {
        let mut g = self.thread_locks.lock().unwrap();
        if g.get(thread_id).is_some_and(|l| Arc::strong_count(l) == 1) {
            g.remove(thread_id);
        }
    }

    pub fn forget(&self, run_id: &str) {
        self.handles.lock().unwrap().remove(run_id);
    }

    /// Subscribe to a thread's hub (`/threads/{id}/stream`): its events from now on. With a
    /// shared log they are relayed from it (`relay`), from its current end when
    /// the thread had no subscriber here (the relay stopped with its last one). The subscription
    /// starts where the relay reaches its mark, after every notice sent before it, as
    /// upstream's thread stream subscribes to the thread's channel: a notice still on its way
    /// here (the `run_done` of a run whose `/wait` returned) is not shown.
    pub async fn subscribe_thread(&self, thread_id: &str) -> ThreadSubscription {
        if let Some(c) = &self.cluster {
            let token = self.marks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.starting.lock().unwrap().insert(token, Starting { thread_id: thread_id.to_string(), head: None, tx });
            match c.mark(token).await {
                Some(head) => return self.started_at_mark(token, thread_id, head, rx).await,
                None => drop(self.starting.lock().unwrap().remove(&token)),
            }
        }
        loop {
            let head = match &self.cluster {
                Some(c) if self.hubs.needs_cursor(thread_id) => Some(c.head().await),
                _ => None,
            };
            if let Some(sub) = self.hubs.subscribe(thread_id, self.cluster.is_some(), head) {
                return sub;
            }
        }
    }

    /// The stream of a sent mark: where the relay reaches the mark, or a resync starts it; at
    /// the mark's head when neither came in [`MARK_WAIT`] (the log's events since then are
    /// relayed from the log).
    async fn started_at_mark(&self, token: u64, thread_id: &str, head: i64, mut rx: tokio::sync::oneshot::Receiver<ThreadSubscription>) -> ThreadSubscription {
        if let Some(s) = self.starting.lock().unwrap().get_mut(&token) {
            s.head = Some(head);
        }
        if let Ok(Ok(sub)) = tokio::time::timeout(MARK_WAIT, &mut rx).await {
            return sub;
        }
        if self.starting.lock().unwrap().remove(&token).is_some() {
            return self.hubs.subscribe(thread_id, true, Some(head)).expect("a subscription from a head");
        }
        rx.await.expect("the relay sends the stream it took")
    }

    /// Start the streams waiting for a sent mark at the mark's head: after `lgs_resync` the mark
    /// may be among the missed notices.
    fn start_waiting_streams(&self) {
        let sent: Vec<Starting> = {
            let mut g = self.starting.lock().unwrap();
            let tokens: Vec<u64> = g.iter().filter(|(_, s)| s.head.is_some()).map(|(t, _)| *t).collect();
            tokens.iter().filter_map(|t| g.remove(t)).collect()
        };
        for s in sent {
            let _ = s.tx.send(self.hubs.subscribe(&s.thread_id, true, s.head).expect("a subscription from a head"));
        }
    }

    /// Publish an event that belongs to no run (`state_update`, run completion). A
    /// non-resumable one is not kept for replays (the Redis log only publishes it).
    pub fn publish_thread(&self, thread_id: &str, event: &str, data: Value, resumable: bool) {
        let ev = Arc::new(SseEvent { id: self.ids.next(), event: event.into(), data, resumable });
        match &self.cluster {
            Some(c) => c.append("", thread_id, ev, resumable, None),
            None => self.hubs.publish(thread_id, ThreadEvent { ev, run_id: None }),
        }
    }

    /// Show a shared-log notice's events on this instance's thread streams, every instance's
    /// alike. Logged events are read after the thread's cursor up to the notice's `upto`, in log
    /// order (with Redis, id order, as upstream's thread streams follow the thread's Redis
    /// stream). A non-resumable run's events, and a thread's published-only ones, come from the
    /// notice, the only place they are. `lgs_marked` starts the stream waiting for that mark
    /// ([`subscribe_thread`](Self::subscribe_thread)). After `lgs_resync` (notices may have been
    /// missed) the streams waiting for a mark start at its head and every followed thread
    /// catches up with the log ([`catch_up`](Self::catch_up)).
    pub(crate) async fn relay(&self, n: &crate::cluster::Notice) -> bool {
        let Some(c) = &self.cluster else { return true };
        if n.channel == "lgs_resync" {
            self.start_waiting_streams();
            return self.catch_up().await;
        }
        if n.channel == "lgs_caught_up" {
            let head = n.payload.get("head").and_then(Value::as_i64).unwrap_or(i64::MAX);
            return self.relay_all(head).await;
        }
        if n.channel == "lgs_marked" {
            let started = n.payload.get("token").and_then(Value::as_u64).and_then(|t| self.starting.lock().unwrap().remove(&t));
            if let Some(s) = started {
                let head = n.payload.get("head").and_then(Value::as_i64).unwrap_or(0);
                let _ = s.tx.send(self.hubs.subscribe(&s.thread_id, true, Some(head)).expect("a subscription from a head"));
            }
            return true;
        }
        if n.channel != "lgs_stream" {
            return true;
        }
        let thread_id = n.payload.get("thread_id").and_then(Value::as_str).unwrap_or_default();
        if !self.hubs.has_subscribers(thread_id) {
            return true;
        }
        let upto = n.payload.get("upto").and_then(Value::as_i64).unwrap_or(i64::MAX);
        let run_id = n.payload.get("run_id").and_then(Value::as_str).filter(|r| !r.is_empty()).map(String::from);
        if let Some(carried) = n.carried.as_deref().filter(|carried| !carried.logged) {
            let evs = c.take_carried(carried, &mut crate::cluster::Cursor::start()).unwrap_or_default();
            if run_id.is_some() {
                for (_, ev) in evs {
                    self.hubs.publish(thread_id, ThreadEvent { ev, run_id: run_id.clone() });
                }
                return true;
            }
            let read = self.relay_logged(c.as_ref(), thread_id, upto).await;
            for (_, ev) in evs {
                self.hubs.publish(thread_id, ThreadEvent { ev, run_id: None });
            }
            return read;
        }
        self.relay_logged(c.as_ref(), thread_id, upto).await
    }

    /// After notices may have been missed: every followed thread's logged events, up to where
    /// the log is once the notices already sent are relayed.
    pub(crate) async fn catch_up(&self) -> bool {
        let Some(c) = &self.cluster else { return true };
        c.catch_up().await || self.relay_all(i64::MAX).await
    }

    /// Every followed thread's logged events up to `upto` not yet shown on this instance.
    async fn relay_all(&self, upto: i64) -> bool {
        let Some(c) = &self.cluster else { return true };
        let mut read = true;
        for thread_id in self.hubs.subscribed() {
            read &= self.relay_logged(c.as_ref(), &thread_id, upto).await;
        }
        read
    }

    /// A thread's logged events up to global sequence `upto` its streams here have not shown.
    async fn relay_logged(&self, c: &dyn crate::cluster::Cluster, thread_id: &str, upto: i64) -> bool {
        let Some(mut cursor) = self.hubs.cursor(thread_id).filter(|cursor| cursor.after < upto) else { return true };
        let evs = match c.read_thread(thread_id, &mut cursor, upto).await {
            Ok(evs) => evs,
            Err(e) => {
                tracing::warn!(thread_id, error = %e, "reading the thread's log failed; its streams catch up later");
                return false;
            }
        };
        for (run_id, (_, ev)) in evs {
            let run_id = (!run_id.is_empty()).then_some(run_id);
            self.hubs.publish(thread_id, ThreadEvent { ev, run_id });
        }
        self.hubs.set_cursor(thread_id, cursor);
        true
    }
}

// ------------------------------------------------------------------------------ creation

/// A run request body (`RunCreateStateful` / `RunCreateStateless`).
#[derive(Clone, Debug, Default)]
pub struct RunRequest {
    pub body: Map<String, Value>,
    /// Set by the cron scheduler (`configurable["cron_id"]`).
    pub cron_id: Option<String>,
    /// The requesting user (custom auth).
    pub auth: crate::auth::ReqAuth,
    /// Request headers copied into `configurable` (`http.configurable_headers`).
    pub headers: Map<String, Value>,
    /// The run's id when the server chooses it (an MCP call resuming with a request state gets
    /// the id the state derives, as the reference creates it); otherwise a new one. A run with
    /// this id already existing is a 409.
    pub run_id: Option<String>,
}

impl RunRequest {
    pub fn new(body: Map<String, Value>) -> Self {
        RunRequest { body, ..Default::default() }
    }

    /// A request made by `auth` with these `configurable` headers.
    pub fn from(body: Map<String, Value>, auth: crate::auth::ReqAuth, headers: Map<String, Value>) -> Self {
        RunRequest { body, cron_id: None, auth, headers, run_id: None }
    }

    fn get(&self, k: &str) -> Option<&Value> {
        self.body.get(k).filter(|v| !v.is_null())
    }

    fn str(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(Value::as_str)
    }

    /// `stream_mode` as a list (a single string is one mode).
    pub fn stream_modes(&self) -> Vec<String> {
        match self.get("stream_mode") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
            _ => vec!["values".into()],
        }
    }

    /// `checkpoint_id` as upstream's `_get_ids` takes it: a falsy value is none, a UUID in any
    /// spelling its canonical form, anything else 422.
    fn checkpoint_id(&self) -> ApiResult<Option<String>> {
        match self.body.get("checkpoint_id") {
            None | Some(Value::Null | Value::Bool(false)) => Ok(None),
            Some(Value::String(s)) if s.is_empty() => Ok(None),
            Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Ok(None),
            Some(Value::Array(a)) if a.is_empty() => Ok(None),
            Some(Value::Object(o)) if o.is_empty() => Ok(None),
            Some(Value::String(s)) => uuid::Uuid::parse_str(s).map(|u| Some(u.to_string())).map_err(|_| ApiError::unprocessable("Invalid checkpoint ID")),
            Some(_) => Err(ApiError::unprocessable("Invalid checkpoint ID")),
        }
    }

    /// `on_disconnect`: `cancel` stops the run when a streaming client goes away.
    pub fn cancel_on_disconnect(&self) -> bool {
        self.str("on_disconnect") == Some("cancel")
    }
}

/// Where a run executes and what it was created as.
pub struct Created {
    pub run: Run,
    pub handle: Arc<RunHandle>,
}

const MISSING_RUN_TARGET: &str = "Thread or assistant not found.";

/// Create a run on `thread_id` (or on a fresh temporary thread when `None`) and queue it.
pub async fn create_run(app: &App, thread_id: Option<&str>, req: RunRequest) -> ApiResult<Created> {
    let aid_raw = req.str("assistant_id").unwrap_or_default().to_string();
    let aid = app.assistant_id(&aid_raw);
    // upstream's `_get_ids`: the ids are checked before any is looked up
    if uuid::Uuid::parse_str(&aid).is_err() {
        let ids = app.graphs.ids().join(", ");
        return Err(ApiError::unprocessable(format!(
            "Invalid assistant: '{aid_raw}'. Must be either:\n- A valid assistant UUID, or\n- One of the registered graphs: {ids}"
        )));
    }
    let checkpoint_id = req.checkpoint_id()?;
    let (assistant, stored_thread) = match thread_id {
        Some(t) => app.meta.assistant_and_thread(&aid, t).await?,
        None => (app.meta.assistant_get(&aid).await?, None),
    };
    let Some(assistant) = assistant else {
        return Err(app.worded(ApiError::not_found(MISSING_RUN_TARGET), || format!("assistant {aid} not found")));
    };
    if app.graphs.get(&assistant.graph_id).is_none() {
        return Err(app.graph_not_found(&assistant.graph_id));
    }
    if thread_id.is_none() && req.get("command").and_then(|c| c.get("resume")).is_some_and(|r| !r.is_null()) {
        return Err(ApiError::bad_request("You must provide a thread_id when resuming."));
    }
    let has = |k: &str| req.get(k).and_then(Value::as_object).is_some_and(|m| !m.is_empty());
    if req.get("config").and_then(|c| c.get("configurable")).and_then(Value::as_object).is_some_and(|m| !m.is_empty()) && has("context") {
        return Err(ApiError::bad_request(
            "Cannot specify both configurable and context. Prefer setting context alone. Context was introduced in LangGraph 0.6.0 \
             and is the long term planned replacement for configurable.",
        ));
    }
    let mut req = req;
    if app.http_cfg.disable_webhooks {
        req.body.remove("webhook");
    }
    if let Some(url) = req.str("webhook").filter(|u| !u.is_empty()) {
        crate::webhook::validate(url, &app.settings.webhooks).await?;
    }
    // a thread-less run gets a thread of its own, removed afterwards unless `on_completion: keep`
    let temporary = thread_id.is_none() && req.str("on_completion").unwrap_or("delete") == "delete";
    let tid = match thread_id {
        Some(t) => t.to_string(),
        None => new_id(),
    };
    // custom auth: `threads.create_run` (may change the metadata, or filter the thread) and
    // `assistants.read` for user-created assistants
    let mut req_md = req.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut thread_filter = None;
    if app.auth.is_some() {
        let kwargs: Map<String, Value> = ["input", "command", "config", "context", "stream_mode", "interrupt_before", "interrupt_after", "webhook", "checkpoint_id"]
            .iter()
            .filter_map(|k| req.get(k).map(|v| (k.to_string(), v.clone())))
            .collect();
        let value = json!({
            "thread_id": if temporary { Value::Null } else { json!(tid) },
            "assistant_id": assistant.assistant_id, "run_id": Value::Null, "status": "pending", "metadata": req_md,
            "prevent_insert_if_inflight": req.get("prevent_insert_if_inflight").cloned().unwrap_or(json!(true)),
            "multitask_strategy": req.str("multitask_strategy").unwrap_or("enqueue"),
            "if_not_exists": req.str("if_not_exists").unwrap_or("reject"),
            "after_seconds": req.get("after_seconds").cloned().unwrap_or(json!(0)), "kwargs": kwargs,
        });
        let (filter, value) = app.authorize(&req.auth, "threads", "create_run", value).await?;
        req_md = value.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
        thread_filter = filter;
        if assistant.metadata.get("created_by").and_then(Value::as_str) != Some("system") {
            let (afilter, _) = app.authorize(&req.auth, "assistants", "read", json!({"assistant_id": assistant.assistant_id})).await?;
            if !crate::auth::passes(&assistant.metadata, afilter.as_ref()) {
                return Err(app.worded(ApiError::not_found(MISSING_RUN_TARGET), || format!("assistant {aid} not found")));
            }
        }
    }
    let thread = match stored_thread {
        Some(t) if !crate::auth::passes(&t.metadata, thread_filter.as_ref()) => return Err(app.worded(ApiError::not_found(MISSING_RUN_TARGET), || format!("thread {tid} not found"))),
        Some(t) => t,
        None if thread_id.is_none() || req.str("if_not_exists") == Some("create") => {
            // a thread made for the run carries its graph, assistant and metadata
            let mut md = Map::new();
            md.insert("graph_id".into(), json!(assistant.graph_id));
            md.insert("assistant_id".into(), json!(assistant.assistant_id));
            md.extend(req_md.clone());
            let mut t = Thread::new(tid.clone(), md);
            t.ttl = app.settings.default_thread_ttl.clone().map(|mut d| {
                d.refresh();
                d
            });
            app.meta.thread_put(t.clone()).await.during(|| format!("failed to insert thread {tid}"))?;
            t
        }
        None => return Err(app.worded(ApiError::not_found(MISSING_RUN_TARGET), || format!("thread {tid} not found"))),
    };
    let strategy = req.str("multitask_strategy").unwrap_or("enqueue").to_string();
    // the thread's active runs, which only `reject` (refuses) and `interrupt` / `rollback` (cancel
    // them) look at: not read for `enqueue`, the default
    let active: Vec<Run> = if matches!(strategy.as_str(), "reject" | "interrupt" | "rollback") {
        app.meta.run_list(&tid).await.during(|| format!("failed to get in-flight runs for thread {tid}"))?.into_iter().filter(|r| r.status.is_active()).collect()
    } else {
        Vec::new()
    };
    if !active.is_empty() && strategy == "reject" {
        return Err(ApiError::conflict("Thread is already running a task. Wait for it to finish or choose a different multitask strategy."));
    }
    let mut metadata = req_md;
    metadata.insert("assistant_id".into(), json!(assistant.assistant_id));
    // the run's config metadata, as upstream's production server merges it: the assistant's, the
    // thread's as stored before this run (a thread the run creates: its new metadata), the
    // request's config metadata, the run's
    let mut config_metadata = assistant.metadata.clone();
    config_metadata.extend(thread.metadata.clone());
    if let Some(Value::Object(m)) = req.get("config").and_then(|c| c.get("metadata")) {
        config_metadata.extend(m.clone());
    }
    config_metadata.extend(metadata.clone());
    let run_id = match &req.run_id {
        Some(id) => {
            if app.meta.run_get(id).await?.is_some() {
                return Err(ApiError::conflict(format!("Run {id} already exists")));
            }
            id.clone()
        }
        None => new_id(),
    };
    let kwargs = build_kwargs(&req, &assistant, &tid, &run_id, &config_metadata, temporary, checkpoint_id);
    let after = req.get("after_seconds").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
    let created_at = crate::crons::iso(chrono::Utc::now() + chrono::Duration::milliseconds((after * 1000.0) as i64));
    let run = Run {
        run_id: run_id.clone(),
        thread_id: tid.clone(),
        assistant_id: assistant.assistant_id.clone(),
        metadata,
        status: RunStatus::Pending,
        kwargs,
        multitask_strategy: strategy.clone(),
        created_at,
        updated_at: now(),
        cancel_reason: None,
        cancel_action: None,
        attempt: 1,
        drains: 0,
        resume: false,
    };
    // `N_JOBS_PER_WORKER=0` (the API-only side of the split mode): never own runs — a run is
    // free for a queue worker to claim at once (this instance would otherwise hold its lease
    // and starve the workers it shares the database with)
    let owner = match app.workers_max {
        0 => None,
        _ => app.cluster.as_ref().map(|c| (c.instance_id(), c.lease().as_secs_f64())),
    };
    // the run and its thread `busy` together (one commit with a shared database); a chosen id is
    // stored only if no run has it (concurrent requests with one id make one run)
    let (gid, aid) = (assistant.graph_id.clone(), assistant.assistant_id.clone());
    let mut busy = |t: &mut Thread| {
        if t.status != ThreadStatus::Busy {
            t.metadata.insert("graph_id".into(), json!(gid));
            t.metadata.insert("assistant_id".into(), json!(aid));
            t.config = json!({"configurable": {}});
        }
        t.status = ThreadStatus::Busy;
        t.updated_at = now();
        if let Some(ttl) = &mut t.ttl {
            ttl.refresh();
        }
    };
    let early = app.cluster.as_ref().filter(|_| app.workers_max == 0).map(|c| c.subscribe());
    if !app.meta.run_create(run.clone(), owner, req.run_id.is_some(), &mut busy).await? {
        return Err(ApiError::conflict(format!("Run {run_id} already exists")));
    }
    if matches!(strategy.as_str(), "interrupt" | "rollback") {
        let reason = format!("superseded by run {run_id} (multitask_strategy={strategy})");
        for r in &active {
            cancel_run(app, r, &strategy, &reason).await;
        }
    }
    tracing::info!(run_id = %run_id, thread_id = %tid, assistant_id = %assistant.assistant_id, multitask_strategy = %strategy, "run created");
    let handle = spawn(app, run.clone(), temporary);
    *handle.early.lock().unwrap() = early;
    Ok(Created { run, handle })
}

/// A run's `feedback_keys`, if any.
pub fn feedback_keys(kwargs: &Value) -> Option<Vec<String>> {
    let keys: Vec<String> = kwargs.get("feedback_keys")?.as_array()?.iter().filter_map(|k| k.as_str().map(String::from)).collect();
    (!keys.is_empty()).then_some(keys)
}

/// `get_feedback_urls`: LangSmith `create_presigned_feedback_tokens(run_id, keys)` as
/// `{key: url}` (`LANGSMITH_API_KEY`, `LANGSMITH_ENDPOINT`).
async fn feedback_urls(http: &reqwest::Client, run_id: &str, keys: &[String]) -> Result<Value, Fail> {
    let env = |a: &str, b: &str| std::env::var(a).ok().or_else(|| std::env::var(b).ok()).filter(|v| !v.is_empty());
    let endpoint = env("LANGSMITH_ENDPOINT", "LANGCHAIN_ENDPOINT").unwrap_or_else(|| "https://api.smith.langchain.com".into());
    let Some(key) = env("LANGSMITH_API_KEY", "LANGCHAIN_API_KEY") else {
        // the reference reports this as an internal error of the run
        tracing::warn!("feedback_keys: no LangSmith API key (LANGSMITH_API_KEY)");
        return Err(quantum_agent::errors::fail("LangSmithAuthError", "An internal error occurred"));
    };
    let body: Vec<Value> = keys.iter().map(|k| json!({"run_id": run_id, "feedback_key": k, "expires_in": {"days": 0, "hours": 3, "minutes": 0}})).collect();
    let url = format!("{}/feedback/tokens", endpoint.trim_end_matches('/'));
    let res = http.post(&url).header("x-api-key", key).timeout(Duration::from_secs(30)).json(&body).send().await;
    let res = res.map_err(|e| quantum_agent::errors::fail("LangSmithConnectionError", format!("Connection error caused failure to POST /feedback/tokens: {e}")))?;
    let status = res.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        tracing::warn!(%status, "feedback_keys: LangSmith refused the API key");
        return Err(quantum_agent::errors::fail("LangSmithAuthError", "An internal error occurred"));
    }
    if !status.is_success() {
        return Err(quantum_agent::errors::fail("LangSmithError", format!("Failed to POST /feedback/tokens. HTTP {status}")));
    }
    let tokens: Vec<Value> = res.json().await.map_err(|e| quantum_agent::errors::fail("LangSmithError", e.to_string()))?;
    Ok(Value::Object(keys.iter().zip(tokens).map(|(k, t)| (k.clone(), t.get("url").cloned().unwrap_or(Value::Null))).collect()))
}

/// Start executing a stored run on a tokio task (in the encryption context of the request
/// that created it).
pub fn spawn(app: &App, run: Run, temporary: bool) -> Arc<RunHandle> {
    spawn_after(app, run, temporary, Vec::new())
}

/// [`spawn`] a run whose earlier attempts logged `logged` (taken over from another instance).
fn spawn_after(app: &App, run: Run, temporary: bool, logged: Vec<Arc<SseEvent>>) -> Arc<RunHandle> {
    let resumable = run.kwargs.get("resumable").and_then(Value::as_bool).unwrap_or(false);
    let handle = app.runs.new_handle_after(&run.run_id, &run.thread_id, resumable, logged);
    let ctx = crate::encryption::current_context();
    tokio::spawn(app.runs.work.track(crate::encryption::with_context(ctx, execute(app.clone(), run, handle.clone(), temporary))));
    handle
}

/// The run's `kwargs` as the reference reports them.
fn build_kwargs(req: &RunRequest, a: &crate::model::Assistant, thread_id: &str, run_id: &str, metadata: &Map<String, Value>, temporary: bool, checkpoint_id: Option<String>) -> Value {
    let mut config = match req.get("config") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    let request_configurable = config.get("configurable").and_then(Value::as_object).cloned().unwrap_or_default();
    let request_context = req.get("context").and_then(Value::as_object).cloned().filter(|m| !m.is_empty());
    // a context is mirrored into configurable (marked), else configurable into the context
    let (user_configurable, run_context) = match &request_context {
        Some(ctx) => {
            let mut c = ctx.clone();
            c.insert("__context_provided__".into(), json!(true));
            (c, ctx.clone())
        }
        None => (request_configurable.clone(), request_configurable),
    };
    let mut configurable = Map::new();
    if let Some(Value::Object(c)) = a.config.get("configurable") {
        configurable.extend(c.clone());
    }
    configurable.extend(user_configurable);
    if let Some(c) = checkpoint_id {
        configurable.insert("checkpoint_id".into(), json!(c));
    }
    if let Some(Value::Object(c)) = req.get("checkpoint") {
        configurable.extend(c.clone());
    }
    configurable.remove("cron_id");
    if let Some(c) = &req.cron_id {
        configurable.insert("cron_id".into(), json!(c));
    }
    for (k, v) in &req.headers {
        configurable.insert(k.clone(), v.clone());
    }
    for (k, v) in req.auth.configurable() {
        configurable.insert(k.into(), v);
    }
    configurable.insert("langgraph_request_id".into(), json!(uuid::Uuid::new_v4().to_string()));
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    configurable.insert("__request_start_time_ms__".into(), json!(ms));
    configurable.insert("__after_seconds__".into(), json!(req.get("after_seconds").cloned().unwrap_or(json!(0))));
    configurable.insert("run_id".into(), json!(run_id));
    configurable.insert("thread_id".into(), json!(thread_id));
    configurable.insert("graph_id".into(), json!(a.graph_id));
    configurable.insert("assistant_id".into(), json!(a.assistant_id));
    // the request's / assistant's `user_id`, else the authenticated user's identity
    let uid = configurable.get("user_id").and_then(Value::as_str).filter(|u| !u.is_empty()).map(String::from);
    configurable.insert("user_id".into(), json!(uid.unwrap_or_else(|| req.auth.identity().unwrap_or("").to_string())));
    config.insert("configurable".into(), Value::Object(configurable));
    // assistant config keys other than configurable (tags, recursion_limit, …) under the request's
    if let Value::Object(ac) = &a.config {
        for (k, v) in ac {
            if k != "configurable" && !config.contains_key(k) {
                config.insert(k.clone(), v.clone());
            }
        }
    }
    config.insert("metadata".into(), Value::Object(metadata.clone()));
    let mut context = match &a.context {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    context.extend(run_context);
    let command = req.get("command").cloned().unwrap_or(Value::Null);
    let durability = req.str("durability").map(String::from).unwrap_or_else(|| match req.get("checkpoint_during") {
        Some(Value::Bool(false)) => "exit".into(),
        _ => "async".into(),
    });
    json!({
        "input": req.get("input").cloned().unwrap_or(Value::Null),
        "command": command,
        "config": config,
        "context": context,
        "stream_mode": req.stream_modes(),
        "interrupt_before": req.get("interrupt_before").cloned().unwrap_or(Value::Null),
        "interrupt_after": req.get("interrupt_after").cloned().unwrap_or(Value::Null),
        "webhook": req.get("webhook").cloned().unwrap_or(Value::Null),
        "feedback_keys": req.get("feedback_keys").cloned().unwrap_or(Value::Null),
        "temporary": temporary,
        "subgraphs": req.get("stream_subgraphs").and_then(Value::as_bool).unwrap_or(false),
        "resumable": req.get("stream_resumable").and_then(Value::as_bool).unwrap_or(false),
        "checkpoint_during": req.get("checkpoint_during").cloned().unwrap_or(json!(true)),
        "durability": durability,
    })
}

/// Stop an active run (`interrupt`: keep what it saved; `rollback`: also drop the run and its
/// checkpoints). A run executing on another instance is cancelled there.
pub async fn cancel_run(app: &App, run: &Run, action: &str, reason: &str) {
    if let Some(h) = app.runs.handle(&run.run_id).filter(|h| !h.is_done()) {
        h.request_cancel(action, reason);
        return;
    }
    if let Some(c) = &app.cluster {
        c.cancel(&run.run_id, action, reason).await;
    }
}

// ------------------------------------------------------------------------------ execution

/// What the event converter needs to decorate engine events as the server reports them.
struct EvCtx {
    modes: HashSet<String>,
    subgraphs: bool,
    thread_id: String,
    run_id: String,
    /// The run's `configurable` (checkpoint configs in `checkpoints`/`debug` events).
    configurable: Map<String, Value>,
    /// `config["metadata"]` plus `run_id` (task events).
    task_metadata: Map<String, Value>,
}

/// The task id of a subgraph namespace's first level (`node:task_id|…`).
pub fn ns_task_id(ns: &str) -> Option<&str> {
    ns.split('|').next()?.split_once(':').map(|(_, t)| t)
}

impl EvCtx {
    fn wants(&self, mode: &str) -> bool {
        self.modes.contains(mode)
    }

    fn ckpt_config(&self, ns: &str, id: &str, map: Option<&Map<String, Value>>) -> Value {
        let mut c = Map::new();
        c.insert("checkpoint_ns".into(), json!(ns));
        for (k, v) in &self.configurable {
            c.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if let Some(map) = map {
            let mut m = map.clone();
            m.insert(ns.into(), json!(id));
            c.insert("checkpoint_map".into(), Value::Object(m));
        }
        c.insert("checkpoint_id".into(), json!(id));
        json!({ "configurable": c })
    }

    fn checkpoint_payload(&self, c: &CheckpointEvent, debug: bool) -> Value {
        // a subgraph checkpoint's ancestors (`parents`, recorded by the engine from its
        // `checkpoint_map`)
        let parents = (!c.checkpoint_ns.is_empty()).then(|| c.metadata.get("parents").and_then(Value::as_object).cloned().unwrap_or_default());
        let tasks: Vec<Value> = c
            .tasks
            .iter()
            .map(|t| {
                let sub_cfg = match &t.state {
                    Some(quantum_agent::types::TaskState::Ns(ns)) => Some(json!({"thread_id": self.thread_id, "checkpoint_ns": ns})),
                    _ => None,
                };
                let mut m = Map::new();
                m.insert("id".into(), json!(t.id));
                m.insert("name".into(), json!(t.name));
                if let Some(e) = &t.error {
                    m.insert("error".into(), json!(e));
                } else {
                    if let Some(r) = t.result.as_ref().filter(|r| !r.is_empty()) {
                        m.insert("result".into(), Value::Object(r.iter().cloned().collect()));
                    }
                    m.insert("interrupts".into(), Value::Array(t.interrupts.iter().map(|i| interrupt_output_json(i)).collect()));
                }
                // `debug` reports a subgraph task's config as its `checkpoint`
                match (sub_cfg, debug) {
                    (Some(cfg), true) => m.insert("checkpoint".into(), cfg),
                    (Some(cfg), false) => m.insert("state".into(), json!({ "configurable": cfg })),
                    (None, _) => m.insert("state".into(), Value::Null),
                };
                Value::Object(m)
            })
            .collect();
        // a checkpoint saved before this run (re-emitted when resuming) keeps the bare parent
        // config it was saved with
        let earlier = c.metadata.get("run_id").and_then(Value::as_str) != Some(self.run_id.as_str());
        let mut p = Map::new();
        p.insert("config".into(), self.ckpt_config(&c.checkpoint_ns, &c.checkpoint_id, parents.as_ref()));
        let parent_config = match (c.parent_checkpoint_id.as_deref(), earlier) {
            (None, _) => Value::Null,
            (Some(id), true) => {
                let mut cfg = Map::new();
                cfg.insert("checkpoint_id".into(), json!(id));
                cfg.insert("checkpoint_ns".into(), json!(c.checkpoint_ns));
                cfg.insert("thread_id".into(), json!(self.thread_id));
                if let Some(par) = &parents {
                    let mut map = par.clone();
                    map.insert(c.checkpoint_ns.clone(), json!(id));
                    cfg.insert("checkpoint_map".into(), Value::Object(map));
                }
                json!({ "configurable": cfg })
            }
            (Some(id), false) => self.ckpt_config(&c.checkpoint_ns, id, parents.as_ref()),
        };
        p.insert("parent_config".into(), parent_config);
        p.insert("values".into(), lc(quantum_agent::stream::state_json(&c.values)));
        // a checkpoint of this run is reported with the loop's own keys (the run metadata is
        // added when it is saved); one saved earlier with everything it was saved with
        let metadata = if earlier {
            c.metadata.clone()
        } else {
            let own: Map<String, Value> = ["source", "step", "parents"]
                .iter()
                .filter_map(|k| c.metadata.get(*k).map(|v| (k.to_string(), v.clone())))
                .collect();
            Value::Object(own)
        };
        p.insert("metadata".into(), metadata);
        p.insert("next".into(), json!(c.next));
        p.insert("tasks".into(), Value::Array(tasks));
        if debug {
            p.insert("checkpoint".into(), ckpt_ref(&self.thread_id, &c.checkpoint_ns, &c.checkpoint_id, parents.as_ref()));
            p.insert(
                "parent_checkpoint".into(),
                c.parent_checkpoint_id.as_deref().map(|id| ckpt_ref(&self.thread_id, &c.checkpoint_ns, id, parents.as_ref())).unwrap_or(Value::Null),
            );
        }
        Value::Object(p)
    }

    fn task_payload(&self, t: &TaskEvent) -> Value {
        json!({"id": t.id, "name": t.name, "input": lc(t.input.clone()), "triggers": t.triggers, "metadata": self.task_metadata})
    }

    fn task_result_payload(&self, t: &TaskResultEvent) -> Value {
        json!({
            "id": t.id, "name": t.name, "error": t.error,
            "result": Value::Object(t.result.iter().cloned().collect()),
            "interrupts": t.interrupts.iter().map(|i| interrupt_output_json(i)).collect::<Vec<_>>(),
        })
    }

    /// The SSE events for one engine event (`ns`: the subgraph path).
    fn convert(&self, ev: &Event, ns: &[String], out: &mut Vec<(String, Value)>) {
        let name = |mode: &str| if ns.is_empty() { mode.to_string() } else { format!("{mode}|{}", ns.join("|")) };
        let debug = |step: i64, kind: &str, payload: Value| {
            json!({"step": step, "timestamp": quantum_agent::checkpoint::time::utc_now_iso(), "type": kind, "payload": payload})
        };
        match ev {
            Event::Sub { ns: sub, event } => {
                if self.subgraphs {
                    self.convert(event, sub, out);
                }
            }
            Event::Values { state, interrupts } => {
                if self.wants("values") {
                    let mut data = lc(quantum_agent::stream::state_json(state));
                    if let (Some(ints), Value::Object(m)) = (interrupts, &mut data)
                        && !ints.is_empty()
                    {
                        m.insert("__interrupt__".into(), Value::Array(ints.iter().map(|i| interrupt_output_json(i)).collect()));
                    }
                    out.push((name("values"), data));
                }
            }
            Event::Updates { node, writes, cached } => {
                if self.wants("updates") {
                    let w = writes.as_ref().map_or(Value::Null, |w| crate::jsonfmt::lc_objects(quantum_agent::stream::updates_json(w)));
                    let mut m = Map::new();
                    m.insert(node.clone(), w);
                    if *cached {
                        m.insert("__metadata__".into(), json!({"cached": true}));
                    }
                    out.push((name("updates"), Value::Object(m)));
                }
            }
            Event::Interrupt(ints) => {
                if self.wants("updates") {
                    let list: Vec<Value> = ints.iter().map(|i| interrupt_output_json(i)).collect();
                    out.push((name("updates"), json!({ "__interrupt__": list })));
                }
            }
            Event::Checkpoint(c) => {
                if self.wants("checkpoints") {
                    out.push((name("checkpoints"), self.checkpoint_payload(c, false)));
                }
                if self.wants("debug") {
                    out.push((name("debug"), debug(c.step, "checkpoint", self.checkpoint_payload(c, true))));
                }
            }
            Event::Task(t) => {
                if self.wants("tasks") {
                    out.push((name("tasks"), self.task_payload(t)));
                }
                if self.wants("debug") {
                    out.push((name("debug"), debug(t.step, "task", self.task_payload(t))));
                }
            }
            Event::TaskResult(t) => {
                if self.wants("tasks") {
                    out.push((name("tasks"), self.task_result_payload(t)));
                }
                if self.wants("debug") {
                    out.push((name("debug"), debug(t.step, "task_result", self.task_result_payload(t))));
                }
            }
            Event::Custom(v) => {
                if self.wants("custom") {
                    out.push((name("custom"), (**v).clone()));
                }
            }
            Event::Messages(m) => {
                if self.wants("messages") || self.wants("messages-tuple") {
                    out.push((name("messages"), json!([lc(m.message.clone()), m.metadata])));
                }
            }
            Event::Tools(p) => {
                if self.wants("tools") {
                    out.push((name("tools"), (**p).clone()));
                }
            }
        }
    }
}

/// How a run ended.
enum Outcome {
    Done(Result<(), Fail>),
    Cancelled(CancelRequest),
}

/// How long a finishing run waits for its events to reach the shared log (the writer retries
/// a batch for a minute, as upstream retries a publish, then gives it up).
const FLUSH_TIMEOUT: Duration = Duration::from_secs(75);

pub fn cancel_reason(action: &str) -> String {
    format!("{action} requested via POST /threads/{{thread_id}}/runs/{{run_id}}/cancel")
}

pub fn bulk_cancel_reason(action: &str) -> String {
    format!("{action} requested via POST /runs/cancel")
}

/// `cancel_reason` of a run stopped because its streaming client disconnected.
pub const DISCONNECT_REASON: &str = "client disconnected from the run stream (on_disconnect=cancel)";

fn after_seconds(run: &Run) -> f64 {
    run.kwargs.pointer("/config/configurable/__after_seconds__").and_then(Value::as_f64).unwrap_or(0.0)
}

/// `QUANTUM_AGENT_DEFAULT_RECURSION_LIMIT` (upstream `langgraph_api.utils.config`, default 10011):
/// the `recursion_limit` for runs whose config does not give one. (The engine's own default of
/// 25 applies only without the server.)
fn default_recursion_limit() -> i64 {
    std::env::var("QUANTUM_AGENT_DEFAULT_RECURSION_LIMIT").ok().and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(10_011)
}

/// `BG_JOB_TIMEOUT_SECS` (upstream, default 86400): how long one run may execute before it is
/// stopped with the `timeout` status.
fn run_timeout() -> Duration {
    let secs = std::env::var("BG_JOB_TIMEOUT_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(86_400);
    Duration::from_secs(secs)
}

/// Execute a queued run: wait for `after_seconds` and the thread, run the graph, record the
/// result, publish its completion and call its webhook.
///
/// An attempt that fails on a transient database error (or panics) is put back in the queue
/// and retried here, resumed from its last checkpoint when it saved one (`BG_JOB_MAX_RETRIES`:
/// "When a run fails with a retriable error, it is placed back in the queue and resumed from
/// the last checkpointed step"); past the retry limit it fails with `exceeded max attempts`.
async fn execute(app: App, run: Run, h: Arc<RunHandle>, temporary: bool) {
    let tid = run.thread_id.clone();
    let ctx = crate::encryption::current_context();
    let mut run = run;
    // between failed attempts: 0.5 s doubling to 30 s (the database is likely still down)
    let mut pause = Duration::from_millis(500);
    loop {
        // each attempt on a task of its own: a panic ends the attempt, not the run
        let attempt = tokio::spawn(crate::encryption::with_context(ctx.clone(), execute_run(app.clone(), run.clone(), h.clone(), temporary))).await;
        let why = match attempt {
            Ok(Ok(finished)) => {
                if finished {
                    retain(&app, h, run.run_id.clone());
                }
                break;
            }
            Ok(Err(e)) => e.message,
            Err(e) if e.is_panic() => format!("panic: {}", crate::supervise::panic_message(e.into_panic())),
            Err(_) => break,
        };
        if h.is_done() {
            break;
        }
        tracing::warn!(run_id = %run.run_id, attempt = run.attempt, error = %why, "run attempt failed on a retriable error; requeueing");
        crate::metrics::RUN_FAILED_RETRIABLE.add(1);
        match requeue(&app, &run).await {
            Some(r) => {
                run = r;
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(30));
            }
            None => {
                h.release();
                break;
            }
        }
    }
    app.runs.prune_thread_lock(&tid);
}

/// Keep a finished run's handle around for joins and resumes for a while, then free it. With a
/// shared log (Postgres or Redis) the handle holds the events and the output in-process, so it
/// goes as soon as no live stream reads it and the finished run is visible in the shared log —
/// joins and resumes then read the shared log, as upstream's streams live in Redis. In memory a
/// resumable run stays joinable for `RESUMABLE_STREAM_TTL_SECONDS`; a non-resumable run's events
/// are never replayed (a later join starts at the end, as the reference's), so they are dropped
/// as soon as no live stream reads them, while its output stays for `/join` (as JSON text: kept
/// parsed, with the last values beside it, it held ~45 KB per W1 run for those 10 minutes).
fn retain(app: &App, h: Arc<RunHandle>, run_id: String) {
    let app2 = app.clone();
    let keep = if h.resumable { app.settings.resumable_retention } else { app.settings.stream_retention };
    tokio::spawn(async move {
        let live_streams_gone = || async {
            // anyone but this task and the handles map may still read the events
            while Arc::strong_count(&h) > 1 + usize::from(app2.runs.holds(&run_id)) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        if let Some(c) = app2.cluster.clone() {
            live_streams_gone().await;
            // the shared log takes the run's events and end asynchronously: wait until they are
            // written there, so later joins and resumes read them
            let _ = tokio::time::timeout(Duration::from_secs(10), c.flush()).await;
            app2.runs.forget(&run_id);
            return;
        }
        live_streams_gone().await;
        h.compact();
        tokio::time::sleep(keep).await;
        app2.runs.forget(&run_id);
    });
}

/// Put a run whose attempt failed back in the queue (pending, next attempt, resumed from its
/// last checkpoint if it saved one). Retried until the database answers; `None` when the run
/// is no longer active or the server is stopping (the run is then recovered elsewhere).
async fn requeue(app: &App, run: &Run) -> Option<Run> {
    let mut delay = Duration::from_millis(250);
    loop {
        if app.shutting_down() {
            return None;
        }
        // a checkpoint of this run: continue from it; none yet: start again from the input
        let latest = match app.saver.latest(&run.thread_id, "").await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(run_id = %run.run_id, error = %e.repr(), "reading the run's checkpoint failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(10));
                continue;
            }
        };
        let resume = latest.and_then(|l| l.meta.get("run_id").and_then(Value::as_str).map(|id| id == run.run_id)).unwrap_or(false);
        let mut requeued = false;
        let r = app
            .meta
            .run_modify(&run.run_id, &mut |r: &mut Run| {
                // still this attempt's: while the database was down the lease lapsed and another
                // instance may have taken the run over (a later attempt) or finished it
                if r.status.is_active() && r.attempt == run.attempt {
                    r.status = RunStatus::Pending;
                    r.attempt += 1;
                    r.resume = resume;
                    r.updated_at = now();
                    requeued = true;
                }
            })
            .await;
        match r {
            Ok(Some(r)) if requeued => return Some(r),
            Ok(_) => return None,
            Err(e) => {
                tracing::warn!(run_id = %run.run_id, error = %e, "requeueing the run failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(10));
            }
        }
    }
}

/// A failure of the graph that is the database's, not the run's (a lost connection, a server
/// restart): the attempt is retried instead of failing the run.
fn transient_failure(f: &Fail) -> bool {
    f.is_transient()
}

/// One attempt; `true` when the run finished here (its handle is then kept for a while).
async fn execute_run(app: App, run: Run, h: Arc<RunHandle>, temporary: bool) -> DbResult<bool> {
    // a run not started yet at shutdown stays pending (picked up after a restart)
    let mut stop = app.stop.subscribe();
    // `N_JOBS_PER_WORKER=0` (the reference's API-only mode): never claim — the run stays
    // pending and another instance takes it over. The handle is dropped (not `release`d, which
    // would fix its output to null): a `/join` on this instance then reads the executing
    // instance's output from the shared log.
    if app.workers_max == 0 {
        tracing::info!(run_id = %run.run_id, "N_JOBS_PER_WORKER=0: not executing runs here");
        app.runs.forget(&run.run_id);
        // wake the workers now (upstream's API enqueues the run for its queue workers at once);
        // without it they found the run only at their next sweep (once per lease)
        if let Some(c) = &app.cluster {
            c.run_queued(&run.thread_id).await;
        }
        return Ok(false);
    }
    let delay = after_seconds(&run);
    if delay > 0.0 && run.attempt == 1 {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs_f64(delay)) => {}
            c = h.cancelled() => return finish_cancelled_pending(&app, &run, &h, &c).await.map(|()| false),
            _ = crate::state::stopped(&mut stop) => { h.release(); return Ok(false); }
        }
    }
    let lock = app.runs.thread_lock(&run.thread_id);
    // claim it: `running`, owned by this instance (with a shared database, once no run executes
    // on its thread on any instance and none was queued before it). The instance's lock of the
    // thread is held from the claim to the end of the execution, but not while the claim waits
    // for a run ahead in the queue: that run may be this instance's own, requeued after a failed
    // attempt and needing the lock for its next one (soak90-enc-d5d3-r2: held across the wait,
    // both runs — and every later run of the thread — stayed pending for good).
    let (owner, lease) = match &app.cluster {
        Some(c) => (c.instance_id().to_string(), c.lease().as_secs_f64()),
        None => (String::new(), 0.0),
    };
    let (run, _guard, permit) = loop {
        let guard = tokio::select! {
            g = lock.clone().lock_owned() => g,
            c = h.cancelled() => return finish_cancelled_pending(&app, &run, &h, &c).await.map(|()| false),
            _ = crate::state::stopped(&mut stop) => { h.release(); return Ok(false); }
        };
        if app.shutting_down() {
            h.release();
            return Ok(false);
        }
        // `N_JOBS_PER_WORKER` (upstream, default 10): a run is claimed only with a worker slot,
        // as upstream's queue claims only as many runs as it has free workers; until then it
        // stays `pending`. `biased`: a cancel wins over a slot freed at the same moment.
        let permit = tokio::select! {
            biased;
            c = h.cancelled() => return finish_cancelled_pending(&app, &run, &h, &c).await.map(|()| false),
            p = app.worker_slots.clone().acquire_owned() => p.map_err(|_| crate::meta::DbError::new("worker slots closed", false))?,
            _ = crate::state::stopped(&mut stop) => { h.release(); return Ok(false); }
        };
        let pending_cancel = h.cancel.borrow().clone();
        if let Some(c) = pending_cancel {
            return finish_cancelled_pending(&app, &run, &h, &c).await.map(|()| false);
        }
        match app.meta.run_claim(&run, &owner, lease).await? {
            crate::meta::Claim::Claimed(r) => break (*r, guard, permit),
            // deleted, cancelled or taken while queued
            crate::meta::Claim::Gone => {
                h.release();
                return Ok(false);
            }
            crate::meta::Claim::Busy => {
                drop((guard, permit));
                let notices = app.cluster.as_ref().map(|c| c.subscribe());
                tokio::select! {
                    _ = wait_thread_free(notices, &run.thread_id) => {}
                    c = h.cancelled() => return finish_cancelled_pending(&app, &run, &h, &c).await.map(|()| false),
                    _ = crate::state::stopped(&mut stop) => { h.release(); return Ok(false); }
                }
            }
        }
    };
    let started_at = now();
    // `lg_api_run_queue_wait_time_1st_attempt` / `_retry_attempt`: from creation to the claim
    if let Some(t) = crate::crons::parse_iso(&run.created_at) {
        let w = (chrono::Utc::now() - t).num_milliseconds().max(0) as f64 / 1000.0;
        if run.attempt > 1 { crate::metrics::RUN_QUEUE_WAIT_RETRY.observe(w) } else { crate::metrics::RUN_QUEUE_WAIT_1ST.observe(w) }
    }
    // (its thread is `busy` since the claim)
    h.push("metadata".into(), json!({"run_id": run.run_id, "attempt": run.attempt}));
    tracing::info!(run_id = %run.run_id, thread_id = %run.thread_id, attempt = run.attempt, "run started");
    crate::metrics::RUN_ATTEMPT_STARTED.add(1);

    // a run retried after losing its server too often fails (`BG_JOB_MAX_RETRIES`); drains
    // are handoffs and do not count, but a run drained too often fails on its own
    // (`BG_JOB_MAX_DRAINS`, upstream default 50)
    // the run's graph, as the run was created (upstream's worker reads it from the run's
    // configurable, not from the assistant)
    let graph_id = run.kwargs.pointer("/config/configurable/graph_id").and_then(Value::as_str).map(String::from);
    let drains = run.drains.min(run.attempt.saturating_sub(1));
    let failed_attempts = run.attempt - drains;
    let (mut outcome, last_state) = if failed_attempts > app.settings.max_retries {
        tracing::error!(run_id = %run.run_id, attempt = run.attempt, "Run exceeded max attempts");
        crate::metrics::RUN_EXCEED_MAX_ATTEMPTS_AT_START.add(1);
        let e = quantum_agent::errors::fail(
            "RuntimeError",
            format!(
                "Run {} exceeded max attempts ({}).\n\nThis usually means the agent server processing the run became unhealthy and the run was \
                 re-queued repeatedly. Check the run logs for any errors.\n\n",
                run.run_id, app.settings.max_retries
            ),
        );
        (Outcome::Done(Err(e)), None)
    } else if drains > 0 && drains > app.settings.max_drains {
        tracing::error!(run_id = %run.run_id, attempt = run.attempt, drains = drains, "Run exceeded max drains");
        let e = quantum_agent::errors::fail(
            "RuntimeError",
            format!(
                "Run {} was drained {} times without finishing, more than BG_JOB_MAX_DRAINS ({}) allows. This can be caused by many \
                 revisions of the agent server being deployed in quick succession. Consider deploying less frequently to reduce the risk \
                 of this happening.",
                run.run_id, drains, app.settings.max_drains
            ),
        );
        (Outcome::Done(Err(e)), None)
    } else {
        app.workers_active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let control = Arc::new(quantum_agent::runtime::RunControl::default());
        let exec_start = std::time::Instant::now();
        let outcome = run_graph(&app, &run, graph_id.as_deref(), &h, control).await;
        crate::metrics::RUN_EXECUTION_LATENCY.observe(exec_start.elapsed().as_secs_f64());
        app.workers_active.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        outcome
    };
    drop(permit);
    // the database failed under the graph: this attempt is retried
    if let Outcome::Done(Err(e)) = &outcome
        && transient_failure(e)
    {
        let msg = match e {
            Fail::Py(k, m) => format!("{k}: {m}"),
            other => other.kind().to_string(),
        };
        return Err(crate::meta::DbError::new(msg, true));
    }
    // `feedback_keys`: LangSmith presigned feedback URLs as a `feedback` event after the graph
    if let (Outcome::Done(Ok(())), Some(keys)) = (&outcome, feedback_keys(&run.kwargs)) {
        match feedback_urls(&app.http, &run.run_id, &keys).await {
            Ok(urls) => h.push("feedback".into(), urls),
            Err(e) => outcome = Outcome::Done(Err(e)),
        }
    }

    let graph = graph_id.as_deref().and_then(|g| app.graphs.get(g)).map(|g| g.graph.clone());
    // drained at shutdown: back to the queue (another instance, or the next process, takes it)
    // to continue from its checkpoint
    if let Outcome::Done(Err(Fail::Py(kind, reason))) = &outcome
        && *kind == "GraphDrained"
    {
        tracing::info!(run_id = %run.run_id, reason = %reason, "run drained; requeued");
        crate::metrics::RUN_ABANDONED_BY_SHUTDOWN.add(1);
        app.meta
            .run_modify(&run.run_id, &mut |r: &mut Run| {
                r.status = RunStatus::Pending;
                r.attempt += 1;
                r.drains += 1;
                r.resume = true;
                r.updated_at = now();
            })
            .await?;
        app.meta.release_lease(&run.run_id).await?;
        h.release();
        return Ok(false);
    }
    if let Outcome::Cancelled(c) = &outcome
        && c.action == "rollback"
    {
        // the run's submitted checkpoint writes were awaited when it stopped
        if let Err(e) = app.saver.delete_for_runs(std::slice::from_ref(&run.run_id)).await {
            tracing::error!(run_id = %run.run_id, error = %e.str_py(), "rollback could not delete the run's checkpoints");
        }
    }
    // a run that ran its graph to the end reports the last checkpoint it streamed, as upstream's
    // worker reports its `RunCheckpointTracker` checkpoint; any other end reads the thread's state back
    let snapshot = match (&graph, last_state) {
        (Some(_), Some(s)) => Some(s),
        (Some(g), None) => match quantum_agent::pregel::get_state(g, &app.saver, &run.thread_id, None, false).await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::error!(run_id = %run.run_id, error = %e.str_py(), "cannot read the thread's state at the run's end");
                None
            }
        },
        (None, _) => None,
    };
    let (status, output, error) = match &outcome {
        Outcome::Done(Ok(())) => {
            let mut out = h.last_values().unwrap_or(Value::Null);
            if let (Some(s), Value::Object(m)) = (&snapshot, &mut out)
                && !s.interrupts.is_empty()
            {
                m.insert("__interrupt__".into(), Value::Array(s.interrupts.iter().map(|i| interrupt_output_json(i)).collect()));
            }
            (RunStatus::Success, out, None)
        }
        Outcome::Done(Err(e)) => {
            let (kind, msg) = match e {
                // upstream's Postgres runtime saves checkpoints through its core over gRPC: a
                // failing save or read reaches the run as the core's `AioRpcError`, whose text
                // keeps the database's out of the run's error
                Fail::Py("CheckpointSaverError", m) if app.meta.is_postgres_runtime() => {
                    tracing::error!(run_id = %run.run_id, error = %m, "checkpointer failed under the run");
                    ("AioRpcError".to_string(), "An internal error occurred".to_string())
                }
                Fail::Py(k, m) => (k.to_string(), m.clone()),
                other => (other.kind().to_string(), String::new()),
            };
            let err = json!({"error": kind, "message": msg});
            h.push("error".into(), err.clone());
            // a run past `BG_JOB_TIMEOUT_SECS` ends `timeout` (the reference's `TimeoutError`
            // maps to the "timeout" status, not "error")
            let status = if kind == "TimeoutError" { RunStatus::Timeout } else { RunStatus::Error };
            (status, json!({ "__error__": err }), Some(err))
        }
        Outcome::Cancelled(c) => {
            let err = json!({"error": "UserInterrupt", "message": c.reason});
            (RunStatus::Interrupted, json!({ "__error__": err }), None)
        }
    };
    let t = now();
    let cancel = match &outcome {
        Outcome::Cancelled(c) => Some(c.clone()),
        _ => None,
    };
    let has_ckpt = snapshot.as_ref().is_some_and(|s| s.checkpoint_id.is_some());
    let values = snapshot.as_ref().filter(|_| has_ckpt).map(|s| lc(quantum_agent::stream::state_json(&s.values)));
    // upstream's worker reports every run it finished, also one whose record is gone (rolled back
    // or deleted meanwhile): the run as claimed then
    let url = run.kwargs.get("webhook").and_then(Value::as_str).filter(|u| !u.is_empty());
    let rollback = cancel.as_ref().is_some_and(|c| c.action == "rollback");
    let hook_values = if temporary || rollback { None } else { values.clone() };
    let (hook_status, hook_error) = match &cancel {
        Some(c) if rollback => ("rollback", Some(json!({"error": "UserRollback", "message": c.reason}))),
        Some(c) => (status.as_str(), Some(json!({"error": "UserInterrupt", "message": c.reason}))),
        None => (status.as_str(), error.clone()),
    };
    let hook_body = |r: Option<&Run>| crate::webhook::payload(r.unwrap_or(&run).to_json(), hook_status, &started_at, &t, hook_values.clone(), hook_error.clone());
    let hook_lease = app.cluster.as_ref().map_or(0.0, |c| webhook_lease(c.lease()).as_secs_f64());
    let webhook = url.map(|_| crate::meta::WebhookCall { owner: &owner, lease_secs: hook_lease, body: &hook_body });
    let held = url.map(|_| HookHeld::new(&app, &run.run_id));
    // the result is recorded whatever it takes: the graph is not run again for a write that
    // failed (retried until the database answers, or the server stops and the run is recovered)
    let done = Recorded { cancel: &cancel, status, t: &t, graph_id: &graph_id, snapshot: snapshot.as_ref(), values: &values, error: &error, webhook: webhook.as_ref() };
    // the run's events are in the shared log before its status says it finished, as upstream
    // publishes each event before the worker records the status: a replay on another instance
    // that sees the run finished finds them (bounded: the log writer gives a batch up after
    // retrying it for a minute; this flush and the one before the run's end share the bound)
    let flushing = std::time::Instant::now();
    if let Some(c) = &app.cluster
        && tokio::time::timeout(FLUSH_TIMEOUT, c.flush()).await.is_err()
    {
        tracing::warn!(run_id = %run.run_id, "stream log not flushed before the run's status; recording it anyway");
    }
    let flush_left = FLUSH_TIMEOUT.saturating_sub(flushing.elapsed());
    let mut wait = Duration::from_millis(250);
    let final_run = loop {
        match record_result(&app, &run, &done).await {
            Ok(Recording::Recorded(r)) => break r,
            Ok(Recording::Superseded) => {
                // the lease lapsed while the database was down and another instance took the run
                // over (a later attempt) or already finished it: that attempt reports the run —
                // its status, thread state and the one webhook — and waiters here follow it
                tracing::warn!(run_id = %run.run_id, attempt = run.attempt, "the run was taken over while its result was being recorded; this attempt's result is dropped");
                h.release();
                return Ok(false);
            }
            Err(e) if app.shutting_down() => return Err(e),
            Err(e) => {
                crate::metrics::RUN_SET_STATUS_ERROR.add(1);
                tracing::warn!(run_id = %run.run_id, error = %e, "recording the run's result failed; retrying");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(10));
            }
        }
    };
    tracing::info!(run_id = %run.run_id, thread_id = %run.thread_id, status = status.as_str(), "run finished");
    match status {
        RunStatus::Success => crate::metrics::RUN_SUCCESS.add(1),
        RunStatus::Interrupted => crate::metrics::RUN_CANCELED_BY_REQUEST.add(1),
        RunStatus::Error | RunStatus::Timeout => crate::metrics::RUN_FAILED_AFTER_RETRY.add(1),
        _ => {}
    }
    app.runs.publish_thread(&run.thread_id, "metadata", json!({"status": "run_done", "run_id": run.run_id}), h.resumable);
    // the run's end is in the shared log before its waiters and streams see it finished, as
    // upstream publishes it before the run's stream ends: a thread stream joined after `/wait`
    // returned does not show the finished run's `run_done`. A run whose events the log gave up
    // streams nothing more: its end is not waited for.
    if let Some(c) = &app.cluster
        && !h.stalled.load(std::sync::atomic::Ordering::SeqCst)
        && tokio::time::timeout(flush_left, c.flush()).await.is_err()
    {
        tracing::warn!(run_id = %run.run_id, "stream log not flushed before the run's end; finishing it anyway");
    }
    h.finish(output);
    if let Some(c) = &app.cluster {
        c.run_done(&run.thread_id).await;
    }
    if let (Some(url), Some(held)) = (url, held) {
        let body = hook_body(final_run.as_ref());
        tokio::spawn(app.runs.work.track(call_webhook(held, url.to_string(), body)));
    }
    if temporary && let Err(e) = delete_thread_data(&app, &run.thread_id).await {
        // the TTL sweeper does not know it: logged, as the reference logs a failed cleanup
        tracing::warn!(run_id = %run.run_id, thread_id = %run.thread_id, error = %e, "deleting the run's temporary thread failed");
    }
    Ok(true)
}

/// A dead instance's webhook call is made by another at most 1.5 times this after its run ended.
const WEBHOOK_LEASE_MAX: Duration = Duration::from_secs(5);

fn webhook_lease(run_lease: Duration) -> Duration {
    run_lease.min(WEBHOOK_LEASE_MAX)
}

struct HookHeld(App, String);

impl HookHeld {
    fn new(app: &App, run_id: &str) -> Self {
        app.runs.webhook_calls_since.lock().unwrap().insert(run_id.to_string(), std::time::Instant::now());
        HookHeld(app.clone(), run_id.to_string())
    }
}

impl Drop for HookHeld {
    fn drop(&mut self) {
        self.0.runs.webhook_calls_since.lock().unwrap().remove(&self.1);
    }
}

async fn call_webhook(held: HookHeld, url: String, body: Value) {
    let HookHeld(app, run_id) = &held;
    crate::webhook::send(&app.http, app.self_call.get(), &app.settings.webhooks, &url, &body).await;
    if let Err(e) = app.meta.webhook_done(run_id).await {
        tracing::warn!(run_id = %run_id, error = %e, "dropping the stored webhook call failed; another instance may make it again");
    }
}

async fn webhook_pass(app: &App, owner: &str, lease: Duration) -> DbResult<()> {
    let slow: Vec<String> = app.runs.webhook_calls_since.lock().unwrap().iter().filter(|(_, t)| t.elapsed() >= lease / 2).map(|(id, _)| id.clone()).collect();
    if !slow.is_empty() {
        app.meta.renew_webhooks(owner, &slow, lease.as_secs_f64()).await?;
    }
    for (run_id, mut body) in app.meta.take_webhooks(owner, lease.as_secs_f64(), 100).await? {
        let Some(url) = body.pointer("/kwargs/webhook").and_then(Value::as_str).map(String::from) else {
            app.meta.webhook_done(&run_id).await?;
            continue;
        };
        tracing::info!(run_id = %run_id, "making the webhook call of a run whose instance stopped before making it");
        body["webhook_sent_at"] = json!(now());
        tokio::spawn(app.runs.work.track(call_webhook(HookHeld::new(app, &run_id), url, body)));
    }
    Ok(())
}

/// What a finished attempt records.
struct Recorded<'a> {
    cancel: &'a Option<CancelRequest>,
    status: RunStatus,
    t: &'a str,
    graph_id: &'a Option<String>,
    snapshot: Option<&'a quantum_agent::types::StateSnapshot>,
    values: &'a Option<Value>,
    error: &'a Option<Value>,
    webhook: Option<&'a crate::meta::WebhookCall<'a>>,
}

/// What recording a finished attempt came to.
enum Recording {
    /// Recorded: the stored run (`None`: rolled back or deleted).
    Recorded(Option<Run>),
    /// The run is no longer this attempt's (taken over by another instance after its lease
    /// lapsed, or finished by that attempt): nothing was recorded.
    Superseded,
}

/// Whether the stored run still belongs to the attempt `run` (a deleted run is nobody's: the
/// attempt records what it can, as before).
fn still_this_attempt(stored: Option<&Run>, run: &Run) -> bool {
    stored.is_none_or(|r| r.attempt == run.attempt && r.status.is_active())
}

/// Record a finished run's status and its thread's state, if the run is still this attempt's.
/// (Upstream's worker records the status inside `async with connect()` and the queue calls the
/// webhook only with a returned result: an attempt whose write fails reports nothing and the
/// run's next attempt is the one reported. Here the write is retried, so an attempt that
/// outlived its lease must check it was not taken over.) The thread first, then the run: a
/// client that sees the run finished sees its thread updated (not still `busy`).
async fn record_result(app: &App, run: &Run, d: &Recorded<'_>) -> DbResult<Recording> {
    let mut ft = |th: &mut Thread| {
        // the thread's graph is the one its last run used
        if let Some(g) = d.graph_id {
            th.metadata.insert("graph_id".into(), json!(g));
        }
        th.updated_at = d.t.to_string();
        th.state_updated_at = d.t.to_string();
        th.has_run_fields = true;
        th.error = d.error.clone();
        if let Some(ttl) = &mut th.ttl {
            ttl.refresh();
        }
        if let Some(s) = d.snapshot {
            if let Some(v) = d.values {
                th.values = Some(v.clone());
            }
            th.interrupts = Some(thread_interrupts(s));
            th.has_next = Some(!s.next.is_empty());
            th.status = if d.error.is_some() {
                ThreadStatus::Error
            } else if !s.next.is_empty() {
                ThreadStatus::Interrupted
            } else {
                ThreadStatus::Idle
            };
        } else {
            th.status = if d.error.is_some() { ThreadStatus::Error } else { ThreadStatus::Idle };
        }
    };
    let rollback = d.cancel.as_ref().is_some_and(|c| c.action == "rollback");
    let mut fr = |r: &mut Run| {
        if !still_this_attempt(Some(r), run) {
            return false;
        }
        if rollback {
            return true;
        }
        r.status = d.status;
        r.updated_at = d.t.to_string();
        if let Some(c) = d.cancel {
            r.cancel_reason = Some(c.reason.clone());
            r.cancel_action = Some(c.action.clone());
        }
        true
    };
    Ok(match app.meta.run_finish(&run.thread_id, &run.run_id, &mut ft, &mut fr, rollback, d.webhook).await? {
        Some(r) => Recording::Recorded(r),
        None => Recording::Superseded,
    })
}

async fn finish_cancelled_pending(app: &App, run: &Run, h: &RunHandle, c: &CancelRequest) -> DbResult<()> {
    let t = now();
    if c.action == "rollback" {
        app.meta.run_delete(&run.run_id).await?;
    } else {
        app.meta
            .run_modify(&run.run_id, &mut |r: &mut Run| {
                r.status = RunStatus::Interrupted;
                r.updated_at = t.clone();
                r.cancel_reason = Some(c.reason.clone());
                r.cancel_action = Some(c.action.clone());
            })
            .await?;
    }
    // the thread is no longer busy unless another run is queued on it
    let busy = app.meta.run_list(&run.thread_id).await?.iter().any(|r| r.run_id != run.run_id && r.status.is_active());
    if !busy {
        app.meta
            .thread_modify(&run.thread_id, &mut |th: &mut Thread| {
                if th.status == ThreadStatus::Busy {
                    th.status = ThreadStatus::Idle;
                }
            })
            .await?;
    }
    h.finish(json!({"__error__": {"error": "UserInterrupt", "message": c.reason}}));
    if let Some(cl) = &app.cluster {
        cl.run_done(&run.thread_id).await;
    }
    Ok(())
}

/// `interrupt_before`/`interrupt_after` of a run: a list of nodes, or `"*"` for every node.
fn interrupt_nodes(v: Option<&Value>, graph: &quantum_agent::graph::Graph) -> Option<Vec<String>> {
    match v? {
        Value::String(s) if s == "*" => Some(graph.nodes.keys().filter(|n| !n.starts_with("__")).cloned().collect()),
        Value::Array(a) => Some(a.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
        _ => None,
    }
}

/// A `Command`'s `update` (a dict, or `[key, value]` pairs) and `goto`: node names and `Send`s
/// (`{"node", "input"}`, `langgraph_api.command.map_cmd`), a single one or a list.
fn run_command(c: &Value) -> Result<Option<RunCommand>, Fail> {
    let update: Vec<(String, Value)> = match c.get("update") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|p| match p.as_array().map(Vec::as_slice) {
                Some([Value::String(k), v]) => Some((k.clone(), v.clone())),
                _ => None,
            })
            .collect(),
        Some(_) => return Err(quantum_agent::errors::fail("InvalidUpdateError", "Command.update must be a dict or a list of [key, value] pairs")),
    };
    let items: Vec<&Value> = match c.get("goto") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
    };
    let (mut goto, mut sends) = (Vec::new(), Vec::new());
    for g in items {
        match g {
            Value::String(s) => goto.push(s.clone()),
            Value::Object(m) => match m.get("node").and_then(Value::as_str) {
                Some(node) => sends.push((node.to_string(), m.get("input").cloned().unwrap_or(Value::Null))),
                None => return Err(quantum_agent::errors::fail("TypeError", "Command.goto: a Send needs a `node` (and an `input`)")),
            },
            _ => return Err(quantum_agent::errors::fail("TypeError", "Command.goto: expected node names or {\"node\", \"input\"} objects")),
        }
    }
    Ok((!update.is_empty() || !goto.is_empty() || !sends.is_empty()).then_some(RunCommand { update, goto, sends }))
}

/// Run the graph of `run` with its kwargs; events go to the run's log. With the outcome, the
/// snapshot of the last root checkpoint the run streamed, when the run succeeded and that
/// checkpoint has no tasks left.
async fn run_graph(
    app: &App,
    run: &Run,
    graph_id: Option<&str>,
    h: &Arc<RunHandle>,
    control: Arc<quantum_agent::runtime::RunControl>,
) -> (Outcome, Option<quantum_agent::types::StateSnapshot>) {
    let kw = &run.kwargs;
    let Some(reg) = graph_id.and_then(|g| app.graphs.get(g)) else {
        return (Outcome::Done(Err(quantum_agent::errors::fail("ValueError", "graph not found"))), None);
    };
    let list = |k: &str| kw.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>());
    let ov = CompileOverrides {
        interrupt_before: interrupt_nodes(kw.get("interrupt_before"), &reg.graph),
        interrupt_after: interrupt_nodes(kw.get("interrupt_after"), &reg.graph),
    };
    let graph = match reg.for_run(&ov) {
        Ok(g) => g,
        Err(e) => return (Outcome::Done(Err(quantum_agent::errors::fail("ValueError", e))), None),
    };
    let user_modes: Vec<String> = list("stream_mode").unwrap_or_default();
    let subgraphs = kw.get("subgraphs").and_then(Value::as_bool).unwrap_or(false);
    let mut modes: Vec<StreamMode> = user_modes.iter().filter_map(|m| StreamMode::parse(if m == "messages-tuple" { "messages" } else { m })).collect();
    modes.push(StreamMode::Values);
    // the checkpoints the run saves, to report the last one (only the user's modes are streamed)
    modes.push(StreamMode::Checkpoints);
    let config = kw.get("config").cloned().unwrap_or(json!({}));
    let configurable = config.get("configurable").and_then(Value::as_object).cloned().unwrap_or_default();
    // a `checkpoint` object's id is kept as sent, and found in any spelling, as upstream's
    let checkpoint_id = configurable.get("checkpoint_id").and_then(Value::as_str).map(|c| uuid::Uuid::parse_str(c).map_or_else(|_| c.to_string(), |u| u.to_string()));
    // `runtime.server_info` (assistant, graph, authenticated user), as upstream derives it from the
    // run's configurable (`_build_server_info`)
    let server_info = quantum_agent::runtime::ServerInfo::from_configurable(&configurable);
    let mut task_metadata = run_config_metadata(run);
    task_metadata.insert("run_id".into(), json!(run.run_id));
    let ctx = EvCtx {
        modes: user_modes.iter().cloned().collect(),
        subgraphs,
        thread_id: run.thread_id.clone(),
        run_id: run.run_id.clone(),
        configurable,
        task_metadata,
    };
    let durability = match kw.get("durability").and_then(Value::as_str) {
        Some("sync") => Durability::Sync,
        Some("exit") => Durability::Exit,
        _ => Durability::Async,
    };
    let context = kw.get("context").filter(|c| c.as_object().is_some_and(|m| !m.is_empty())).cloned();
    // the input: a command (resume / update / goto), a value, or none; a requeued run
    // continues from its checkpoint
    let mut command = None;
    let input = if run.resume {
        Input::None
    } else {
        match kw.get("command").filter(|c| !c.is_null()) {
            Some(c) => {
                command = match run_command(c) {
                    Ok(cmd) => cmd,
                    Err(e) => return (Outcome::Done(Err(e)), None),
                };
                match c.get("resume") {
                    Some(v) if !v.is_null() => Input::Resume(v.clone()),
                    _ => Input::None,
                }
            }
            None => match kw.get("input") {
                None | Some(Value::Null) => Input::None,
                Some(v) => Input::Value(v.clone()),
            },
        }
    };
    let opts = RunOpts {
        durability,
        recursion_limit: config.get("recursion_limit").and_then(Value::as_i64).unwrap_or_else(default_recursion_limit),
        context,
        control: Some(control.clone()),
        checkpoint_id: if run.resume { None } else { checkpoint_id },
        stream: StreamCfg::new(&modes).with_subgraphs(subgraphs),
        store: Some(app.store.clone()),
        metadata: Some(run_checkpoint_metadata(run)),
        metadata_merge: quantum_agent::pregel::MetadataMerge::Server,
        command,
        server_info,
        run_id: Some(run.run_id.clone()),
        tags: config.get("tags").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default(),
        ..Default::default()
    };
    let hh = h.clone();
    let fut = async move {
        let mut last: Option<Box<CheckpointEvent>> = None;
        let mut sink = |ev: Event| {
            match &ev {
                Event::Values { state, .. } => hh.set_last_values(lc(quantum_agent::stream::state_json(state))),
                Event::Checkpoint(c) if c.checkpoint_ns.is_empty() && c.metadata.get(quantum_agent::constants::RELAYED_MODE_KEY).is_none() => {
                    last = Some(c.clone());
                }
                _ => {}
            }
            let mut out = Vec::new();
            ctx.convert(&ev, &[], &mut out);
            for (event, data) in out {
                hh.push(event, data);
            }
        };
        let r = quantum_agent::pregel::invoke(&graph, &app.saver, &run.thread_id, input, &opts, &mut sink).await;
        // a failed run, or a checkpoint with tasks left (an interrupt, also one no event reports:
        // a hidden task's), is read back with its pending writes
        let ended = last.filter(|c| r.is_ok() && c.next.is_empty()).map(|c| final_snapshot(*c));
        (r, ended)
    };
    // shutdown asks running graphs to stop at their next step (and requeues them)
    let mut drain = app.stop.subscribe();
    let drain_requested = async {
        crate::state::stopped(&mut drain).await;
        control.request_drain("server shutting down");
        std::future::pending::<()>().await
    };
    // a cancel stops the run at its next await point and waits for the checkpoint writes it
    // already submitted (upstream: the loop's background tasks are awaited on cancellation), so
    // what was saved is there when the run is finished
    let ctl = control.clone();
    let cancel = async {
        let c = h.cancelled().await;
        ctl.request_cancel(&c.reason);
        c
    };
    tokio::pin!(fut);
    tokio::select! {
        (r, last) = &mut fut => (Outcome::Done(r), last),
        c = cancel => {
            let _ = fut.await;
            (Outcome::Cancelled(c), None)
        }
        // `BG_JOB_TIMEOUT_SECS` (upstream, default 86400): a run that runs longer fails with
        // `timeout` (an `asyncio.TimeoutError` upstream, recorded as the run's `status`)
        _ = tokio::time::sleep(run_timeout()) => {
            (Outcome::Done(Err(quantum_agent::errors::fail("TimeoutError", "Timed out"))), None)
        }
        _ = drain_requested => unreachable!(),
    }
}

/// [`quantum_agent::pregel::get_state`]'s snapshot of a checkpoint the run streamed, without `created_at`
/// (the run end does not read it).
fn final_snapshot(c: CheckpointEvent) -> quantum_agent::types::StateSnapshot {
    quantum_agent::types::StateSnapshot {
        interrupts: c.tasks.iter().flat_map(|t| t.interrupts.iter().cloned()).collect(),
        values: c.values,
        next: c.next,
        checkpoint_id: Some(c.checkpoint_id),
        checkpoint_ns: c.checkpoint_ns,
        metadata: Some(c.metadata),
        parent_checkpoint_id: c.parent_checkpoint_id,
        tasks: c.tasks,
        created_at: None,
    }
}

/// Request-scoped configurable keys, never stored on a checkpoint (upstream's
/// `_TRANSIENT_CONFIGURABLE_KEYS`).
const TRANSIENT_KEYS: [&str; 4] = ["langgraph_request_id", "langgraph_auth_user", "langgraph_auth_user_id", "langgraph_auth_permissions"];

/// The metadata upstream's production server stores on a run's checkpoints, besides the loop's
/// own `source`/`step`/`parents`: the config metadata the run executes with, under the scalar
/// configurable keys, without the request-scoped ones.
pub fn run_checkpoint_metadata(run: &Run) -> Map<String, Value> {
    let config = run.kwargs.get("config");
    let mut m = run_config_metadata(run);
    if let Some(Value::Object(c)) = config.and_then(|c| c.get("configurable")) {
        for (k, v) in c {
            if k.starts_with("__") || matches!(k.as_str(), "checkpoint_id" | "checkpoint_ns" | "checkpoint_map") {
                continue;
            }
            if matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
                m.insert(k.clone(), v.clone());
            }
        }
    }
    for k in TRANSIENT_KEYS {
        m.shift_remove(k);
    }
    m
}

/// The config metadata a run executes with, as upstream's production server gives it to the graph:
/// the stored run's, the run's `graph_id` when that has none, `run_attempt` and the server's keys.
fn run_config_metadata(run: &Run) -> Map<String, Value> {
    let config = run.kwargs.get("config");
    let mut m = match config.and_then(|c| c.get("metadata")) {
        Some(Value::Object(md)) => md.clone(),
        _ => Map::new(),
    };
    if !m.contains_key("graph_id")
        && let Some(g) = config.and_then(|c| c.get("configurable")).and_then(|c| c.get("graph_id"))
    {
        m.insert("graph_id".into(), g.clone());
    }
    m.insert("run_attempt".into(), json!(run.attempt));
    m.insert("langgraph_version".into(), json!(quantum_agent::UPSTREAM_VERSION));
    m.insert("langgraph_api_version".into(), json!(crate::UPSTREAM_API_VERSION));
    // no license check here: upstream's plan without a license with plus features
    m.insert("langgraph_plan".into(), json!("developer"));
    m.insert("langgraph_host".into(), json!(deployment_host()));
    m.insert("langgraph_api_url".into(), std::env::var("QUANTUM_AGENT_API_URL").map_or(Value::Null, Value::String));
    m
}

/// `langgraph_host` as upstream derives it (`langgraph_api.metadata.HOST`): `saas` on LangSmith
/// cloud, `byoc` with a LangSmith host project, else `self-hosted`.
fn deployment_host() -> &'static str {
    if std::env::var("QUANTUM_AGENT_API_VARIANT").is_ok_and(|v| v == "cloud") {
        "saas"
    } else if std::env::var("LANGSMITH_HOST_PROJECT_ID").is_ok_and(|v| !v.is_empty()) {
        "byoc"
    } else {
        "self-hosted"
    }
}

/// Remove a thread with its checkpoints and runs: in one transaction when the records hold the
/// checkpoints; else the record last, so a failed delete leaves the thread to delete again.
pub async fn delete_thread_data(app: &App, thread_id: &str) -> DbResult<()> {
    if let Some(runs) = app.meta.thread_delete_with_checkpoints(&app.saver, thread_id).await? {
        for r in runs {
            app.runs.forget(&r);
        }
        return Ok(());
    }
    let runs_failed = || format!("failed to delete runs for thread {thread_id}");
    app.saver.delete_thread(thread_id).await.map_err(|e| crate::meta::DbError::from(e).during(|| format!("failed to delete checkpoints for thread {thread_id}")))?;
    for r in app.meta.run_list(thread_id).await.during(runs_failed)? {
        app.meta.run_delete(&r.run_id).await.during(runs_failed)?;
        app.runs.forget(&r.run_id);
    }
    app.meta.thread_delete(thread_id).await.during(|| format!("failed to delete thread {thread_id}"))?;
    Ok(())
}

/// Store `t`, a new copy of thread `source`, with copies of `source`'s checkpoints: all or
/// nothing. In one transaction when the records hold the checkpoints; else the record last, so
/// the thread exists only once its checkpoints do, and a failure removes the checkpoints copied
/// (on a task of its own, so a request given up part-way still finishes or removes them).
pub async fn copy_thread_data(app: &App, source: &str, t: Thread) -> DbResult<()> {
    if app.meta.thread_copy_with_checkpoints(&app.saver, source, t.clone()).await? {
        return Ok(());
    }
    let (task_app, source, ctx) = (app.clone(), source.to_string(), crate::encryption::current_context());
    let tracked = app.runs.work.track(crate::encryption::with_context(ctx, async move {
        let app = task_app;
        let target = t.thread_id.clone();
        let r = match copy_checkpoints(&app, &source, &target).await.during(|| format!("failed to copy checkpoint data for thread {source}")) {
            Ok(()) => app.meta.thread_put(t).await.during(|| format!("failed to copy thread {source}")),
            Err(e) => Err(e),
        };
        if r.is_err()
            && let Err(e) = app.saver.delete_thread(&target).await
        {
            tracing::warn!(thread_id = %target, error = %e.str_py(), "removing the checkpoints of a failed thread copy failed");
        }
        r
    }));
    tokio::spawn(tracked).await.unwrap_or_else(|e| Err(crate::meta::DbError::new(format!("thread copy: {e}"), false)))
}

/// Copy a thread's checkpoints to `target`, recording the new thread id in their metadata (as
/// the reference's copy reports it).
async fn copy_checkpoints(app: &App, source: &str, target: &str) -> DbResult<()> {
    use quantum_agent::checkpoint::base::CheckpointConfig;
    let cfg = CheckpointConfig { thread_id: source.into(), any_ns: true, ..Default::default() };
    let mut tuples = app.saver.list_tuples(Some(&cfg), None, None, None).await?;
    tuples.reverse();
    for t in tuples {
        let parent = t.parent_config.as_ref().and_then(|p| p.checkpoint_id.clone());
        let put_cfg = CheckpointConfig::new(target, &t.config.checkpoint_ns, parent.as_deref());
        let mut meta = t.metadata.clone();
        if let Some(m) = meta.as_object_mut().filter(|m| m.contains_key("thread_id")) {
            m.insert("thread_id".into(), json!(target));
        }
        let versions = t.checkpoint.channel_versions.clone();
        let id = t.checkpoint.id.clone();
        app.saver.put_checkpoint(&put_cfg, t.checkpoint, &meta, &versions).await?;
        let at = CheckpointConfig::new(target, &t.config.checkpoint_ns, Some(&id));
        let mut by_task: indexmap::IndexMap<String, Vec<(String, quantum_agent::checkpoint::serde::Typed)>> = indexmap::IndexMap::new();
        for w in t.pending_writes {
            by_task.entry(w.task_id).or_default().push((w.channel, w.value));
        }
        for (task, writes) in by_task {
            app.saver.put_writes_typed(&at, &writes, &task, "").await?;
        }
    }
    Ok(())
}

/// Wait until a run on `thread_id` finishes on another instance (or 1 s passes).
async fn wait_thread_free(notices: Option<tokio::sync::broadcast::Receiver<crate::cluster::Notice>>, thread_id: &str) {
    let tick = tokio::time::sleep(Duration::from_secs(1));
    let Some(mut rx) = notices else {
        tick.await;
        return;
    };
    let wait = async {
        loop {
            match rx.recv().await {
                Ok(n) if n.channel == "lgs_run_done" && n.payload.get("thread_id").and_then(Value::as_str) == Some(thread_id) => return,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => std::future::pending::<()>().await,
            }
        }
    };
    tokio::select! {
        _ = tick => {}
        _ = wait => {}
    }
}

/// A run cut off while executing (its server died): retried from its input with the next
/// attempt, as the reference's runtime retries runs left running; one with a recorded
/// interrupt stays interrupted.
async fn retry_orphan(app: &App, run: &Run) -> DbResult<Option<Run>> {
    if run.status != RunStatus::Running {
        return Ok(Some(run.clone()));
    }
    if run.cancel_action.as_deref() == Some("interrupt") {
        app.meta.run_modify(&run.run_id, &mut |r: &mut Run| r.status = RunStatus::Interrupted).await?;
        return Ok(None);
    }
    // the owner may have recorded the run's result (or requeued it) between the take and here:
    // only the attempt that was taken is retried
    let mut retried = false;
    let r = app
        .meta
        .run_modify(&run.run_id, &mut |r: &mut Run| {
            if r.status == RunStatus::Running && r.attempt == run.attempt {
                r.status = RunStatus::Pending;
                r.attempt += 1;
                r.resume = false;
                r.updated_at = now();
                retried = true;
            }
        })
        .await?;
    match r {
        Some(r) if retried => {
            tracing::warn!(run_id = %run.run_id, attempt = r.attempt, "Retrying a run left running by a server that did not shut down cleanly");
            Ok(Some(r))
        }
        // finished meanwhile: nothing to take over; still pending (requeued by its owner): claim it
        Some(r) if r.status == RunStatus::Pending => Ok(Some(r)),
        _ => Ok(None),
    }
}

/// Take over runs whose owning instance stopped renewing their lease, and execute them here.
/// The API-only side of the split mode (`N_JOBS_PER_WORKER=0`) takes nothing over: taking a run
/// without executing it would just hold its lease away from the workers.
pub async fn reclaim_expired(app: &App) -> DbResult<usize> {
    let Some(c) = app.cluster.clone() else { return Ok(0) };
    if app.workers_max == 0 {
        return Ok(0);
    }
    // this instance's own runs whose lease lapsed (renewed late) stay where they execute
    let own: Vec<String> = app.runs.active().iter().filter(|h| !h.is_done()).map(|h| h.run_id.clone()).collect();
    let taken = match app.meta.take_expired(c.instance_id(), c.lease().as_secs_f64(), &own).await {
        Ok(r) => r,
        Err(e) => {
            crate::metrics::FAILED_TO_FETCH_RUNS.add(1);
            return Err(e);
        }
    };
    // what each taken run needs before it starts here, for all of them at once (in queue order)
    let prepared = futures::future::join_all(taken.into_iter().map(|taken| {
        let c = c.clone();
        async move {
            let Some(r) = retry_orphan(app, &taken).await? else { return Ok::<_, crate::meta::DbError>(None) };
            // one stream per run across attempts (upstream's lives in Redis under the run id): the
            // events of the attempts before are in the shared log, and replays served by this
            // instance's handle start with them (else a `Last-Event-ID` replay here lacks what a
            // client already got from the earlier attempt — soak90-enc-final rs-915d69adcb)
            let logged: Vec<Arc<SseEvent>> = match c.read_run(&r.run_id, &mut crate::cluster::Cursor::start()).await {
                Ok((evs, _)) => evs.into_iter().map(|(_, ev)| ev).collect(),
                Err(e) => {
                    tracing::warn!(run_id = %r.run_id, error = %e, "reading the earlier attempts' events failed; replays here start with this attempt");
                    Vec::new()
                }
            };
            Ok(Some((r, logged)))
        }
    }))
    .await;
    let (mut n, mut failed) = (0, None);
    for p in prepared {
        let (r, logged) = match p {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            // the others still start here (this one is taken over again once its lease lapses)
            Err(e) => {
                failed.get_or_insert(e);
                continue;
            }
        };
        tracing::info!(run_id = %r.run_id, attempt = r.attempt, "took over run");
        let temporary = r.kwargs.get("temporary").and_then(Value::as_bool).unwrap_or(false);
        spawn_after(app, r, temporary, logged);
        n += 1;
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(n),
    }
}

/// Requeue the runs a previous process left behind: pending runs start again; a run that was
/// running when the process died is retried from its input; webhook calls it did not make are
/// made. With a shared database, runs and calls are taken over once their owner's lease expired.
pub async fn recover(app: &App) -> DbResult<()> {
    if app.cluster.is_some() {
        reclaim_expired(app).await?;
        return Ok(());
    }
    webhook_pass(app, "", Duration::from_secs(60)).await?;
    for run in app.meta.run_list_active().await? {
        if app.runs.handle(&run.run_id).is_some() {
            continue;
        }
        let Some(run) = retry_orphan(app, &run).await? else { continue };
        tracing::info!(run_id = %run.run_id, attempt = run.attempt, "recovered pending run");
        let temporary = run.kwargs.get("temporary").and_then(Value::as_bool).unwrap_or(false);
        spawn(app, run, temporary);
    }
    Ok(())
}

/// Background work of a server sharing its database: lease renewal, takeover of expired
/// runs, cancellations sent by other instances, relaying other instances' events to this
/// instance's thread streams, and pruning the shared log.
pub async fn cluster_loop(app: App, mut stop: tokio::sync::watch::Receiver<bool>) {
    let Some(c) = app.cluster.clone() else { return };
    let mut notices = c.subscribe();
    let lease = c.lease();
    // the leases past half their term, checked every sixth of it: a renewal leaves at least a
    // third of the lease, and a run shorter than half of it writes no renewal
    let mut renew = tokio::time::interval(lease / 6);
    // runs queued by an API instance are claimed on their notice (`kick`, below); this pass takes
    // over runs whose owner stopped renewing (it died) and claims queued runs whose notice was
    // lost (a Redis restart): every 10 s, or every lease if that is shorter (2 s at least), one
    // Postgres statement per worker at idle. A takeover lands within 10 s of the lease running out.
    let mut sweep = tokio::time::interval(lease.clamp(Duration::from_secs(2), Duration::from_secs(10)));
    let mut prune = tokio::time::interval(Duration::from_secs(60));
    // stored webhook calls of dead instances are looked for every half webhook lease while runs
    // end somewhere (a call is stored when its run ends) or this instance makes calls, else once
    // per run lease: no statement at idle beyond that
    let hook_lease = webhook_lease(lease);
    let mut hooks = tokio::time::interval(hook_lease / 2);
    let (mut run_ended, mut hooks_passed): (Option<tokio::time::Instant>, Option<tokio::time::Instant>) = (None, None);
    // `lgs_run_done` with `queued` (an API-only instance queued a run): a worker claims it now
    // instead of at the next sweep; bursts coalesce into one claim pass per KICK
    const KICK: Duration = Duration::from_millis(20);
    let mut kick = tokio::time::interval(KICK);
    kick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut kicked = false;
    let mut behind = false;
    loop {
        tokio::select! {
            _ = crate::state::stopped(&mut stop) => break,
            _ = kick.tick(), if kicked => {
                kicked = false;
                if let Err(e) = reclaim_expired(&app).await {
                    app.loops.failed("cluster", format!("claiming queued runs: {e}"));
                }
            }
            _ = renew.tick() => {
                let ids: Vec<String> = app.runs.active().iter().map(|h| h.run_id.clone()).collect();
                // nothing owned, nothing to renew (no statement at idle)
                let r = if ids.is_empty() { Ok(()) } else { app.meta.renew_leases(c.instance_id(), &ids, lease.as_secs_f64()).await };
                match r {
                    Ok(()) => app.loops.beat("cluster"),
                    Err(e) => app.loops.failed("cluster", format!("renewing leases: {e}")),
                }
            }
            _ = sweep.tick() => {
                if let Err(e) = reclaim_expired(&app).await {
                    app.loops.failed("cluster", format!("taking over expired runs: {e}"));
                }
                if behind {
                    behind = !app.runs.catch_up().await;
                }
            }
            _ = prune.tick() => { c.sweep(app.settings.stream_retention, app.settings.resumable_retention).await; }
            // API-only instances (split mode) finish no runs: the workers take over dead ones' calls
            _ = hooks.tick(), if app.workers_max > 0 => {
                let busy = run_ended.is_some_and(|t| t.elapsed() < hook_lease * 2) || !app.runs.webhook_calls_since.lock().unwrap().is_empty();
                if busy || hooks_passed.is_none_or(|t| t.elapsed() >= lease) {
                    hooks_passed = Some(tokio::time::Instant::now());
                    if let Err(e) = webhook_pass(&app, c.instance_id(), hook_lease).await {
                        app.loops.failed("cluster", format!("webhook calls: {e}"));
                    }
                }
            }
            n = notices.recv() => match n {
                Ok(n) if n.channel == "lgs_run_done" && app.workers_max > 0 && n.payload.get("queued").and_then(Value::as_bool) == Some(true) => kicked = true,
                Ok(n) if n.channel == "lgs_run_done" => run_ended = Some(tokio::time::Instant::now()),
                Ok(n) if n.channel == "lgs_cancel" => {
                    let run_id = n.payload.get("run_id").and_then(Value::as_str).unwrap_or_default();
                    if let Some(h) = app.runs.handle(run_id).filter(|h| !h.is_done()) {
                        let action = n.payload.get("action").and_then(Value::as_str).unwrap_or("interrupt");
                        let reason = n.payload.get("reason").and_then(Value::as_str).map(String::from).unwrap_or_else(|| cancel_reason(action));
                        h.request_cancel(action, &reason);
                    }
                }
                Ok(n) if ["lgs_stream", "lgs_resync", "lgs_caught_up", "lgs_marked"].contains(&n.channel.as_str()) => behind |= !app.runs.relay(&n).await,
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "cluster notifications lagged");
                    behind |= !app.runs.catch_up().await;
                }
                Err(_) => break,
            }
        }
    }
    // hand over this instance's pending runs (executing ones release theirs when drained)
    let _ = app.meta.release_pending(c.instance_id()).await;
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn call(r: &axum::Router, method: &str, uri: &str, body: Value) -> Value {
        let req = Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        let b = r.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&b).unwrap()
    }

    async fn chain_app() -> App {
        let mut graphs = crate::GraphRegistry::new();
        graphs.register_factory("chain", crate::testing::counter(&["n0", "n1"], 0)).unwrap();
        crate::AppState::new(crate::ServerConfig::in_memory(graphs)).await
    }

    /// A finished in-memory run stays joinable, but its handle holds only the output as JSON
    /// text: no event log, no parsed output or last values (they were ~45 KB per W1 run, kept
    /// for 10 minutes — rs-dev at 12.7k runs went past 4 GB).
    #[tokio::test]
    async fn finished_runs_keep_only_their_output_text() {
        let app = chain_app().await;
        let r = crate::api::router(app.clone(), None);
        let mut runs = Vec::new();
        for _ in 0..20 {
            let t = call(&r, "POST", "/threads", json!({})).await;
            let tid = t["thread_id"].as_str().unwrap().to_string();
            let out = call(&r, "POST", &format!("/threads/{tid}/runs/wait"), json!({"assistant_id": "chain", "input": {"count": 0}, "stream_mode": ["values", "updates"]})).await;
            assert_eq!(out, json!({"count": 2}));
            let listed = call(&r, "GET", &format!("/threads/{tid}/runs"), json!({})).await;
            runs.push((tid, listed[0]["run_id"].as_str().unwrap().to_string()));
        }
        // the retention task compacts a handle once no live stream holds it (polled every 500 ms)
        let compact = |h: &RunHandle| {
            h.events.lock().unwrap().is_empty() && h.output.lock().unwrap().is_none() && h.last_values.lock().unwrap().is_none() && h.output_text.lock().unwrap().is_some()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            // (no handle held across the wait: a held handle counts as a live stream)
            if runs.iter().all(|(_, id)| compact(&app.runs.handle(id).expect("finished run still joinable"))) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "finished run handles not compacted");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // joins still answer the run's output
        for (tid, id) in &runs {
            assert_eq!(call(&r, "GET", &format!("/threads/{tid}/runs/{id}/join"), json!({})).await, json!({"count": 2}));
        }
    }

    /// A thread-less run is forgotten with its temporary thread when it ends. The stream its
    /// request opens subscribes after `create_run` returns, so the run can end first (a busy
    /// host, the in-process transport: sdk-check `runs_stateless`); its handle, held, keeps the
    /// events until that stream reads them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_stateless_run_keeps_its_events_after_it_ends() {
        let app = chain_app().await;
        let body = json!({"assistant_id": "chain", "input": {"count": 0}, "stream_mode": ["values", "updates"]});
        let c = create_run(&app, None, RunRequest::new(body.as_object().unwrap().clone())).await.unwrap();
        assert_eq!(c.handle.wait_output().await, json!({"count": 2}));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let events: Vec<_> = futures::StreamExt::collect(c.handle.subscribe(0)).await;
        assert_eq!(events.iter().map(|e| e.event.as_str()).collect::<Vec<_>>(), ["metadata", "values", "updates", "values", "updates", "values"]);
    }
}

#[cfg(test)]
#[path = "runs_fence_tests.rs"]
mod fence_tests;
