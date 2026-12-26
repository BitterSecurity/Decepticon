//! [`Cluster`] over Redis (`REDIS_URI`): the cross-instance channel of the production stack.
//! Upstream's production deployment runs on Postgres **and** Redis (`langgraph up` starts
//! `langgraph-redis` and passes `REDIS_URI=redis://langgraph-redis:6379`); Postgres stays the
//! durable store here too (records, checkpoints, store, run leases and claims), Redis carries
//! what instances tell each other.
//!
//! **Upstream source unavailable**: upstream's Redis use lives in its licensed core (the Postgres
//! runtime reaches it over gRPC; `langgraph_api` only reads `REDIS_URI` and pool stats), so its
//! keys, channels and payloads are not public. The public parts are mirrored: the settings
//! (`REDIS_URI_CUSTOM` over `REDIS_URI`, `REDIS_KEY_PREFIX`, `REDIS_CONNECT_TIMEOUT`,
//! `REDIS_MAX_CONNECTIONS`, as `langgraph_api.config`) and event ids in Redis entry-id format
//! (`<ms>-<seq>`, `core_api.proto` `StreamEvent.stream_id`). The data layout follows Aegra
//! (github.com/aegra/aegra v0.12.0, `services/redis_broker.py`), an open implementation of the
//! same production contract:
//!
//! - per resumable run, a replay buffer (list `…cache:{run_id}`: `RPUSH`, kept to the last
//!   10 000, `EXPIRE` refreshed as it is written); entries are JSON `{"seq", "payload",
//!   "run_id", "instance"}` (payload: `{"event", "data"}` here; `"resumable": false` when not).
//!   `seq` is the entry's place in the log, given by one [`APPEND`] script per batch. The
//!   event's id is that place as `<ms>-<n>` on the Redis clock, one authority for every
//!   instance's events. The reference server appends each event with
//!   `XADD thread:{thread_id}:cache *` (observed on the reference server version 0.18.3).
//!   Aegra's per-run event counter
//!   (`…counter:{run_id}`, an `INCR` and an `EXPIRE` per event) is not kept: nothing reads it;
//! - every run's events are published on its channel (`…{run_id}`), carried in the notice of
//!   the write. A non-resumable run's (`stream_resumable` false, the default) are only
//!   published, as upstream's production server does (observed on langgraph-api 0.18.3: one
//!   `PUBLISH` per event, no stored stream; a resumable run's go to a Redis stream, `XADD`): an
//!   instance follows them from its notices, a join gets what is published from then on, and an
//!   event published while no instance listens (a pub/sub reconnect) is not seen again;
//! - a finished run's end in its last notice (`"done": true`, with the run's output for the
//!   followers waiting on it); nothing of it is stored, as upstream keeps no output in Redis
//!   (observed on langgraph-api 0.18.3: a join of a finished run answers from its thread);
//! - cancellation on one channel (`…cancel`, `{"run_id", "action", …}`), handled by the instance
//!   executing the run;
//! - Aegra's `REDIS_CHANNEL_PREFIX` (`aegra:run:`) becomes `{REDIS_KEY_PREFIX}lg:run:`.
//!
//! Beyond Aegra (which serves one thread stream per instance): a thread buffer
//! (`…thread:{thread_id}`, its resumable events only) that `/threads/{id}/stream` follows on
//! every instance up to each notice's `upto`, and `…run_done`
//! (wake runs queued behind a finished one; Aegra queues runs on a Redis list — here runs are
//! claimed from Postgres, as without Redis).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use redis::AsyncCommands;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use super::{Carried, Cluster, Cursor, LoggedEvent, Notice, Written};
use crate::runs::SseEvent;

const REPLAY_MAX_EVENTS: isize = crate::runs::REPLAY_MAX_EVENTS as isize;

enum Write {
    /// `replay`: also into the log (see [`Cluster::append`]).
    Event { run_id: String, thread_id: String, ev: Arc<SseEvent>, replay: bool, written: Option<Written> },
    Done { run_id: String, thread_id: String, output: Value, resumable: bool },
    /// Acknowledged once the writes queued before it are written (or given up).
    Flush(tokio::sync::oneshot::Sender<()>),
}

impl Write {
    /// A thread-only event only published (a non-resumable run's `run_done`). Its batch ends
    /// with it: its notice is out before the thread's next events are in the log, so an
    /// instance reading the log up to any notice's `upto` has shown it first.
    fn published_on_thread(&self) -> bool {
        matches!(self, Write::Event { run_id, replay: false, .. } if run_id.is_empty())
    }
}

struct Keys {
    /// `REDIS_KEY_PREFIX` + `lg:run:`.
    prefix: String,
}

impl Keys {
    fn seq(&self) -> String {
        format!("{}seq", self.prefix)
    }
    fn channel_run(&self, run_id: &str) -> String {
        format!("{}{run_id}", self.prefix)
    }
    fn cache(&self, run_id: &str) -> String {
        format!("{}cache:{run_id}", self.prefix)
    }
    fn thread(&self, thread_id: &str) -> String {
        format!("{}thread:{thread_id}", self.prefix)
    }
    fn channel(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }
    /// Where an instance's [`Cluster::catch_up`] is answered.
    fn caught_up(&self, instance: &str) -> String {
        format!("{}caught-up:{instance}", self.prefix)
    }
    /// Where an instance's [`Cluster::mark`] is answered.
    fn marked(&self, instance: &str) -> String {
        format!("{}marked:{instance}", self.prefix)
    }
    /// An instance's last batch ([`APPEND`]).
    fn last_batch(&self, instance: &str) -> String {
        format!("{}writer:{instance}", self.prefix)
    }
}

/// Retention of resumable runs' logs (seconds), as the sweeper last gave it (non-resumable runs
/// leave nothing in Redis).
struct Retention {
    resumable: AtomicU64,
}

pub struct RedisCluster {
    id: String,
    keys: Arc<Keys>,
    conn: redis::aio::ConnectionManager,
    /// The client, for the health check's PING: a fresh connection answers as soon as the
    /// server is reachable again, while the `ConnectionManager` answers only once its own
    /// reconnect attempt (see [`manager_config`]) succeeds.
    client: redis::Client,
    tx: mpsc::UnboundedSender<Write>,
    notices: broadcast::Sender<Notice>,
    lease: Duration,
    retention: Arc<Retention>,
}

/// `REDIS_URI_CUSTOM`, else `REDIS_URI` (`langgraph_api.config`).
pub fn redis_uri() -> Option<String> {
    ["REDIS_URI_CUSTOM", "REDIS_URI"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

impl RedisCluster {
    /// Connect to `uri` (`redis://…`, `rediss://…`); keys and channels get `REDIS_KEY_PREFIX`.
    /// `database` (the Postgres URI) names the deployment: upstream requires each deployment to
    /// have its own Redis database number, so a Redis (+ prefix) already claimed by another
    /// Postgres database is refused (`…deployment` marker).
    pub async fn connect(uri: &str, database: &str) -> Result<Self, String> {
        let prefix = std::env::var("REDIS_KEY_PREFIX").unwrap_or_default();
        let timeout = std::env::var("REDIS_CONNECT_TIMEOUT").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(10.0);
        #[cfg(feature = "tls")]
        let client = crate::tls::redis_client(uri)?;
        #[cfg(not(feature = "tls"))]
        let client = redis::Client::open(uri).map_err(|e| format!("redis uri: {e}"))?;
        let cfg = manager_config(Duration::from_secs_f64(timeout.max(0.1)));
        let conn = redis::aio::ConnectionManager::new_with_config(client.clone(), cfg).await.map_err(|e| format!("redis connect: {e}"))?;
        let keys = Arc::new(Keys { prefix: format!("{prefix}lg:run:") });
        claim_deployment(&mut conn.clone(), &keys, database).await?;
        let (notices, _) = broadcast::channel(8192);
        let id = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
        tokio::spawn(listen(client.clone(), keys.clone(), notices.clone(), id.clone()));
        let (tx, rx) = mpsc::unbounded_channel();
        let retention = Arc::new(Retention { resumable: AtomicU64::new(crate::state::resumable_stream_ttl().as_secs().max(1)) });
        tokio::spawn(writer(conn.clone(), keys.clone(), rx, id.clone(), retention.clone()));
        Ok(RedisCluster { id, keys, conn, client, tx, notices, lease: crate::cluster::lease_from_env(), retention })
    }
}

/// Reconnect attempts of the shared connection, between which every command waits: the
/// manager's delays are not left to its defaults. redis-rs 0.32 hands `factor` (documented as
/// milliseconds per step, default 100) to backon as the *growth* factor over backon's 1 s
/// minimum, so after a failed first retry the next wait is 100 s capped at 60 s, plus up to
/// 100 % jitter: a Redis restart of a few seconds held every command (the stream log writer,
/// `run_done` before the webhook) for 60–120 s. Here a reconnect is attempted about every
/// second (1–2 s with jitter) and gives up after [`RECONNECT_ATTEMPTS`]; the next command
/// starts over.
const RECONNECT_ATTEMPTS: usize = 6;
const RECONNECT_MAX_DELAY_MS: u64 = 1000;
/// A command on an established connection that gets no answer (a half-open socket).
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Best-effort notices (`run_done`, `run_queued`): their waiters also poll, so a Redis outage
/// costs a short wait, not the run's completion (upstream's `mark_done` failures are logged
/// and the worker goes on to the webhook).
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(2);
/// A cancellation is retried by the manager's reconnects for this long.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

fn manager_config(connect_timeout: Duration) -> redis::aio::ConnectionManagerConfig {
    redis::aio::ConnectionManagerConfig::new()
        .set_connection_timeout(connect_timeout)
        .set_response_timeout(RESPONSE_TIMEOUT)
        .set_factor(2)
        .set_max_delay(RECONNECT_MAX_DELAY_MS)
        .set_number_of_retries(RECONNECT_ATTEMPTS)
}

/// The deployment a Postgres URI names: host, port and database (credentials and options left
/// out).
fn deployment_of(database: &str) -> String {
    let rest = database.split_once("://").map_or(database, |(_, r)| r);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    rest.split('?').next().unwrap_or(rest).to_string()
}

/// Record (or check) which deployment uses this Redis database and prefix.
async fn claim_deployment(conn: &mut redis::aio::ConnectionManager, keys: &Keys, database: &str) -> Result<(), String> {
    let me = deployment_of(database);
    let key = keys.channel("deployment");
    let set: bool = redis::cmd("SET").arg(&key).arg(&me).arg("NX").query_async::<Option<String>>(conn).await.map_err(|e| format!("redis: {e}"))?.is_some();
    if set {
        return Ok(());
    }
    let owner: Option<String> = conn.get(&key).await.map_err(|e| format!("redis: {e}"))?;
    match owner {
        Some(o) if o != me => Err(format!(
            "REDIS_URI is already used by another deployment (database {o}); each deployment needs its own Redis database number (or REDIS_KEY_PREFIX)"
        )),
        _ => Ok(()),
    }
}

/// Keep the subscriptions (runs' channels by pattern, `cancel`, `run_done`), reconnecting with
/// a delay after failures; notices carry the names the server's consumers use (`lgs_stream`
/// with the run id, `lgs_cancel`, `lgs_run_done`), and `lgs_resync` once subscribed: notices sent
/// meanwhile were missed; `lgs_caught_up` with the log's head answers this instance's
/// [`Cluster::catch_up`], `lgs_marked` its [`Cluster::mark`]. A notice a writer's retried
/// pipeline sends again is dropped.
async fn listen(client: redis::Client, keys: Arc<Keys>, out: broadcast::Sender<Notice>, instance: String) {
    let (cancel, run_done, caught_up, marked) = (keys.channel("cancel"), keys.channel("run_done"), keys.caught_up(&instance), keys.marked(&instance));
    // per writing instance, its last batch and the channels it notified
    let mut sent: std::collections::HashMap<String, (u64, std::collections::HashSet<String>)> = std::collections::HashMap::new();
    loop {
        match client.get_async_pubsub().await {
            Ok(mut ps) => {
                let subscribed = ps.subscribe(&cancel).await.is_ok() && ps.subscribe(&run_done).await.is_ok() && ps.psubscribe(format!("{}*", keys.prefix)).await.is_ok();
                if subscribed {
                    let _ = out.send(Notice { channel: "lgs_resync".into(), payload: Value::Null, carried: None });
                    let mut msgs = ps.on_message();
                    while let Some(m) = msgs.next().await {
                        let ch = m.get_channel_name().to_string();
                        let raw: String = m.get_payload().unwrap_or_default();
                        let mut parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                        let notice = if ch == cancel {
                            // a pattern subscription sees it too: only the plain one is taken
                            if m.from_pattern() {
                                continue;
                            }
                            Notice { channel: "lgs_cancel".into(), payload: parsed, carried: None }
                        } else if ch == run_done {
                            if m.from_pattern() {
                                continue;
                            }
                            Notice { channel: "lgs_run_done".into(), payload: parsed, carried: None }
                        } else if ch == caught_up {
                            Notice { channel: "lgs_caught_up".into(), payload: json!({"head": raw.parse::<i64>().unwrap_or(i64::MAX)}), carried: None }
                        } else if ch == marked {
                            let (token, head) = raw.split_once(':').unwrap_or_default();
                            Notice { channel: "lgs_marked".into(), payload: json!({"token": token.parse::<u64>().ok(), "head": head.parse::<i64>().unwrap_or(0)}), carried: None }
                        } else if let Some(rest) = ch.strip_prefix(&keys.prefix) {
                            // a run's channel, or a thread's (thread-only events, no run)
                            let run_id = if uuid::Uuid::parse_str(rest).is_ok() {
                                rest
                            } else if rest.starts_with("thread-events:") {
                                ""
                            } else {
                                continue;
                            };
                            let instance = parsed.get("instance").cloned().unwrap_or(Value::Null);
                            if let (Some(inst), Some(batch)) = (instance.as_str(), parsed.get("batch").and_then(Value::as_u64)) {
                                if sent.len() > 1024 {
                                    sent.clear();
                                }
                                let (last, chans) = sent.entry(inst.to_string()).or_default();
                                if batch > *last {
                                    *last = batch;
                                    chans.clear();
                                }
                                if batch < *last || !chans.insert(ch.clone()) {
                                    continue;
                                }
                            }
                            let thread_id = parsed.get("thread_id").cloned().unwrap_or(Value::Null);
                            let done = parsed.get("done").cloned().unwrap_or(Value::Null);
                            let output = parsed.get_mut("output").map(Value::take).unwrap_or(Value::Null);
                            let logged = parsed.get("logged").and_then(Value::as_bool).unwrap_or(true);
                            let upto = parsed.get("upto").cloned().unwrap_or(Value::Null);
                            let carried = match (parsed.get("prev").and_then(Value::as_i64), parsed.get_mut("entries").map(Value::take)) {
                                (Some(prev), Some(Value::Array(es))) => {
                                    let raw = es.into_iter().filter_map(|e| if let Value::String(s) = e { Some(s) } else { None }).collect();
                                    Some(Arc::new(Carried { prev, raw, logged }))
                                }
                                _ => None,
                            };
                            Notice { channel: "lgs_stream".into(), payload: json!({"run_id": run_id, "thread_id": thread_id, "instance": instance, "done": done, "output": output, "upto": upto}), carried }
                        } else {
                            continue;
                        };
                        let _ = out.send(notice);
                    }
                    tracing::warn!("redis pub/sub connection closed");
                } else {
                    tracing::warn!("redis subscribe failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "redis pub/sub connect failed"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// How long a write to Redis is retried before its events are given up (upstream retries a
/// publish for about a minute, then the run stops streaming).
const WRITE_RETRY: Duration = Duration::from_secs(60);

/// Evaluate `$op` (one attempt, a `RedisResult`) until it succeeds or [`WRITE_RETRY`] passed
/// (backoff 50 ms doubling to 2 s); the connection manager reconnects in between.
macro_rules! retried {
    ($op:expr) => {{
        let deadline = tokio::time::Instant::now() + WRITE_RETRY;
        let mut delay = Duration::from_millis(50);
        loop {
            match $op {
                Ok(v) => break Ok(v),
                Err(e) if tokio::time::Instant::now() + delay >= deadline => break Err(e),
                Err(e) => {
                    tracing::warn!(error = %e, "stream log: redis write failed; retrying");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
            }
        }
    }};
}

/// Append a batch's kept entries in one step, each with its place in the log: the global sequence
/// (`KEYS[1]`), from which an entry's event id comes ([`log_id`]), so every instance's events get
/// their ids where they are appended, in the log's order. The sequence is `ms * 1000 + n`
/// with `ms` the Redis clock (`TIME`) and `n` counting the entries of that millisecond, as a Redis
/// Streams id `<ms>-<n>`; a sequence already ahead of the clock (a burst, or an older server's
/// microsecond sequence) goes on from where it is.
///
/// `KEYS[2]` records the writer's last batch (`ARGV[1]` its number) with its first sequence, so a
/// batch whose reply was lost is not appended again ([`append`]). `ARGV[2]` the number of
/// entries, `ARGV[3]` the buffer TTL, `ARGV[4]` [`REPLAY_MAX_EVENTS`], then the entries as JSON
/// objects without their sequence, then per buffer (`KEYS[3..]`) the indexes of its entries
/// (`1,2,5`) and what else it needs (`r` trim to `ARGV[4]`, `e` its TTL, `t` its TTL when it has
/// none). Returns {the first sequence, each buffer's length after the push}.
const APPEND: &str = "local batch, n, ttl, max = ARGV[1], tonumber(ARGV[2]), ARGV[3], tonumber(ARGV[4])
local t = redis.call('TIME')
local floor = (tonumber(t[1]) * 1000 + math.floor(tonumber(t[2]) / 1000)) * 1000
local v = redis.call('INCRBY', KEYS[1], n)
if v - n + 1 < floor then
  v = floor + n - 1
  redis.call('SET', KEYS[1], string.format('%.0f', v))
end
local first = v - n + 1
local entries = {}
for i = 1, n do
  entries[i] = '{\"seq\":' .. string.format('%.0f', first + i - 1) .. ',' .. string.sub(ARGV[4 + i], 2)
end
local out = {first}
for j = 1, #KEYS - 2 do
  local key, vals = KEYS[2 + j], {}
  for i in string.gmatch(ARGV[4 + n + 2 * j - 1], '%d+') do vals[#vals + 1] = entries[tonumber(i)] end
  out[#out + 1] = redis.call('RPUSH', key, unpack(vals))
  local flags = ARGV[4 + n + 2 * j]
  if string.find(flags, 'r', 1, true) then redis.call('LTRIM', key, -max, -1) end
  if string.find(flags, 'e', 1, true) or (string.find(flags, 't', 1, true) and redis.call('TTL', key) == -1) then
    redis.call('EXPIRE', key, ttl)
  end
end
redis.call('SET', KEYS[2], batch .. ':' .. string.format('%.0f', first), 'EX', 120)
return out";

/// Run an [`APPEND`] (retried as [`retried`] does): a retry first asks whether the batch is in
/// already (its reply lost), and then answers its first sequence without appending it again.
async fn append(conn: &redis::aio::ConnectionManager, cmd: &redis::Cmd, writer: &str, batch_no: u64) -> redis::RedisResult<Vec<i64>> {
    let mut sent = false;
    retried!(
        async {
            if sent {
                let last: Option<String> = redis::cmd("GET").arg(writer).query_async(&mut conn.clone()).await?;
                let first = last.as_deref().and_then(|l| l.split_once(':')).filter(|(b, _)| b.parse() == Ok(batch_no)).and_then(|(_, f)| f.parse().ok());
                if let Some(first) = first {
                    return Ok(vec![first]);
                }
            }
            sent = true;
            cmd.query_async::<Vec<i64>>(&mut conn.clone()).await
        }
        .await
    )
}

/// The event id of the log's entry at sequence `seq` ([`APPEND`]): `<ms>-<n>`.
fn log_id(seq: i64) -> String {
    format!("{}-{}", seq / 1000, seq % 1000)
}

/// An entry as [`APPEND`] writes it, byte for byte: readers find their place in a buffer by
/// comparing the entry they last read.
fn with_seq(seq: i64, template: &str) -> String {
    format!("{{\"seq\":{seq},{}", &template[1..])
}

/// The most entry bytes a run's notice carries: every instance receives every notice, so a
/// batch past this (large `values` events) is announced without its entries and read from the
/// log by the readers that follow the run.
const CARRY_MAX_BYTES: usize = 16 * 1024;

/// The largest run output a run's end notice carries: every instance receives every notice, and
/// Redis drops a subscriber past its pub/sub output buffer limit (by default 32 MB, or 8 MB for
/// 60 s). A larger output's end is announced without it, and its waiters answer from the run's
/// thread.
const END_OUTPUT_MAX_BYTES: usize = 1024 * 1024;

/// Batch queued writes: the kept entries in one [`APPEND`], then one pipeline (finished runs'
/// outputs, then one notice per run of the batch on its channel, as Aegra's `put` publishes after
/// caching). Writes are retried while Redis is unreachable (a restart); a batch that cannot be
/// written within [`WRITE_RETRY`] is given up: its events are counted as lost
/// (`lg_api_streaming_data_loss_counter`, upstream's `streaming_data_loss_counter`) and, as
/// upstream, the run stops streaming (its later events are dropped too) while it still finishes.
async fn writer(conn: redis::aio::ConnectionManager, keys: Arc<Keys>, mut rx: mpsc::UnboundedReceiver<Write>, instance: String, retention: Arc<Retention>) {
    let mut stopped: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut bufs = Buffers::default();
    let mut batch_no: u64 = 0;
    while let Some(first) = rx.recv().await {
        let publish_start = std::time::Instant::now();
        let mut queued = vec![first];
        while queued.len() < 500 && !queued.last().is_some_and(Write::published_on_thread) {
            match rx.try_recv() {
                Ok(w) => queued.push(w),
                Err(_) => break,
            }
        }
        let (mut batch, mut flushes) = (Vec::with_capacity(queued.len()), Vec::new());
        for w in queued {
            match w {
                Write::Flush(ack) => flushes.push(ack),
                w => batch.push(w),
            }
        }
        batch_no += 1;
        write_batch(&conn, &keys, batch, batch_no, &instance, &retention, &mut stopped, &mut bufs, publish_start).await;
        for ack in flushes {
            let _ = ack.send(());
        }
    }
}

/// What the writer knows of the buffers it writes: when it last refreshed a buffer's TTL, and
/// which buffers its last pushes showed over [`REPLAY_MAX_EVENTS`] (trimmed with their next
/// write; readers read the last [`REPLAY_MAX_EVENTS`] entries, so a longer list reads the same).
#[derive(Default)]
struct Buffers {
    refreshed: std::collections::HashMap<String, std::time::Instant>,
    over: std::collections::HashSet<String>,
    /// Per run being written: the sequence of its last entry (its next notice's
    /// [`Carried::prev`]).
    last: std::collections::HashMap<String, i64>,
    /// The last sequence this writer appended: its notices' `upto`.
    top: i64,
}

/// A buffer's TTL is refreshed at most this often by its writes (and always when its run
/// finishes): a buffer lives at least its TTL less this after its last write.
const TTL_REFRESH: Duration = Duration::from_secs(1);

impl Buffers {
    fn needs_refresh(&mut self, key: &str, now: std::time::Instant) -> bool {
        // buffers whose run's end this writer did not see (thread-only events, a run finished
        // elsewhere) are forgotten once their refresh is due anyway
        if self.refreshed.len() > 4096 {
            self.refreshed.retain(|_, t| now.duration_since(*t) < TTL_REFRESH);
            if self.over.len() > 4096 {
                self.over.clear();
            }
            // runs whose end this writer did not write (handed over): their readers read the log once
            if self.last.len() > 4096 {
                self.last.clear();
            }
        }
        match self.refreshed.get(key) {
            Some(t) if now.duration_since(*t) < TTL_REFRESH => false,
            _ => {
                self.refreshed.insert(key.to_string(), now);
                true
            }
        }
    }
}

/// A run's notice in one batch (or a thread's, for thread-only events).
struct RunNotice<'a> {
    run: String,
    thread: String,
    /// The run ended in this batch: its output.
    finished: Option<&'a Value>,
    /// [`Carried::prev`].
    prev: i64,
    /// [`Carried::logged`].
    logged: bool,
    /// Its entries in this batch while they fit [`CARRY_MAX_BYTES`]; `bytes` all of them.
    entries: Vec<String>,
    bytes: usize,
}

/// One buffer's part of an [`APPEND`]: its entries (indexes into the batch's kept entries, from
/// 1) and whether one is resumable (only those extend the buffer's TTL, as upstream's thread
/// streams expire after their last resumable event).
struct Push {
    key: String,
    entries: Vec<usize>,
    resumable: bool,
}

/// One batch of [`writer`]: retried, or given up (its runs stop streaming). Per buffer, the
/// batch's entries go in one `RPUSH` (in order), its TTL is refreshed once (see
/// [`TTL_REFRESH`]) and it is trimmed only when it was seen over its size.
#[allow(clippy::too_many_arguments)]
async fn write_batch(
    conn: &redis::aio::ConnectionManager,
    keys: &Keys,
    mut batch: Vec<Write>,
    batch_no: u64,
    instance: &str,
    retention: &Retention,
    stopped: &mut std::collections::HashSet<String>,
    bufs: &mut Buffers,
    publish_start: std::time::Instant,
) {
    if batch.is_empty() {
        return;
    }
    // events of runs that stopped streaming are not written
    batch.retain(|w| match w {
        Write::Event { run_id, .. } if stopped.contains(run_id) => {
            super::STREAMING_DATA_LOSS.fetch_add(1, Ordering::Relaxed);
            false
        }
        _ => true,
    });
    let lose = |batch: Vec<Write>, stopped: &mut std::collections::HashSet<String>| {
        let ended: std::collections::HashSet<&str> = batch.iter().filter_map(|w| if let Write::Done { run_id, .. } = w { Some(run_id.as_str()) } else { None }).collect();
        for w in &batch {
            if let Write::Event { run_id, .. } = w {
                super::STREAMING_DATA_LOSS.fetch_add(1, Ordering::Relaxed);
                if !run_id.is_empty() && !ended.contains(run_id.as_str()) {
                    stopped.insert(run_id.clone());
                }
            }
        }
        for run_id in ended {
            stopped.remove(run_id);
        }
    };
    let resumable_ttl = retention.resumable.load(Ordering::Relaxed) as i64;
    let now = std::time::Instant::now();
    let mut templates: Vec<String> = Vec::new();
    let mut pushes: Vec<Push> = Vec::new();
    for w in &batch {
        let Write::Event { run_id, thread_id, ev, replay: true, .. } = w else { continue };
        let mut entry = json!({"payload": {"event": ev.event, "data": ev.data}, "run_id": run_id, "instance": instance});
        if !ev.resumable {
            entry["resumable"] = json!(false);
        }
        templates.push(entry.to_string());
        let i = templates.len();
        let cache = (!run_id.is_empty()).then(|| keys.cache(run_id));
        for key in cache.into_iter().chain([keys.thread(thread_id)]) {
            match pushes.iter_mut().find(|p| p.key == key) {
                Some(p) => {
                    p.entries.push(i);
                    p.resumable |= ev.resumable;
                }
                None => pushes.push(Push { key, entries: vec![i], resumable: ev.resumable }),
            }
        }
    }
    let first = if templates.is_empty() {
        0
    } else {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(APPEND).arg(2 + pushes.len()).arg(keys.seq()).arg(keys.last_batch(instance));
        for p in &pushes {
            cmd.arg(&p.key);
        }
        cmd.arg(batch_no).arg(templates.len()).arg(resumable_ttl).arg(REPLAY_MAX_EVENTS).arg(&templates);
        for p in &pushes {
            let ids = p.entries.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
            let mut flags = String::new();
            if bufs.over.remove(&p.key) {
                flags.push('r');
            }
            if !p.resumable {
                flags.push('t');
            } else if bufs.needs_refresh(&p.key, now) {
                flags.push('e');
            }
            cmd.arg(ids).arg(flags);
        }
        match append(conn, &cmd, &keys.last_batch(instance), batch_no).await {
            Ok(reply) => {
                // lengths only from the batch's first append (a repeated one does not push)
                for (p, len) in pushes.iter().zip(reply.iter().skip(1)) {
                    if *len > REPLAY_MAX_EVENTS as i64 {
                        bufs.over.insert(p.key.clone());
                    }
                }
                bufs.top = reply[0] + templates.len() as i64 - 1;
                reply[0]
            }
            Err(e) => {
                tracing::error!(error = %e, events = templates.len(), "stream log write to redis failed; events dropped (runs stop streaming)");
                lose(batch, stopped);
                return;
            }
        }
    };
    let mut runs: Vec<RunNotice> = Vec::new();
    let mut ended = Vec::new();
    let mut seqs: Vec<i64> = Vec::new();
    let mut kept = templates.iter();
    let mut seq = first - 1;
    for w in &batch {
        let (run_id, thread_id) = match w {
            Write::Event { run_id, thread_id, .. } | Write::Done { run_id, thread_id, .. } => (run_id, thread_id),
            Write::Flush(_) => continue,
        };
        // one notice per run, and per thread for thread-only events (no run)
        let i = match runs.iter().position(|r| r.run == *run_id && r.thread == *thread_id) {
            Some(i) => i,
            None => {
                let prev = bufs.last.get(run_id).copied().unwrap_or(-1);
                let logged = match w {
                    Write::Event { replay, .. } => *replay,
                    Write::Done { resumable, .. } => *resumable,
                    Write::Flush(_) => true,
                };
                runs.push(RunNotice { run: run_id.clone(), thread: thread_id.clone(), finished: None, prev, logged, entries: Vec::new(), bytes: 0 });
                runs.len() - 1
            }
        };
        match w {
            // published only: no sequence (0), no buffer, always carried by its notice
            Write::Event { run_id, ev, replay: false, .. } => {
                let entry = json!({"event_id": ev.id, "payload": {"event": ev.event, "data": ev.data}, "seq": 0, "run_id": run_id, "instance": instance}).to_string();
                let r = &mut runs[i];
                r.bytes += entry.len();
                r.entries.push(entry);
            }
            Write::Event { run_id, .. } => {
                seq += 1;
                seqs.push(seq);
                let template = kept.next().expect("a template per kept entry");
                if !run_id.is_empty() {
                    bufs.last.insert(run_id.clone(), seq);
                    let entry = with_seq(seq, template);
                    let r = &mut runs[i];
                    r.bytes += entry.len();
                    if r.bytes <= CARRY_MAX_BYTES {
                        r.entries.push(entry);
                    }
                }
            }
            Write::Done { run_id, thread_id, output, resumable } => {
                if *resumable {
                    ended.push((run_id, thread_id));
                }
                runs[i].finished = Some(output);
                bufs.last.remove(run_id);
            }
            Write::Flush(_) => {}
        }
    }
    let mut pipe = redis::pipe();
    for (run_id, thread_id) in ended {
        // a resumable run's events for `RESUMABLE_STREAM_TTL_SECONDS` from its end
        let cache = keys.cache(run_id);
        pipe.expire(&cache, resumable_ttl).ignore();
        bufs.refreshed.remove(&cache);
        bufs.over.remove(&cache);
        // the thread's buffer gets its full TTL from its last run's end (its refreshes while
        // the run was written may have been skipped)
        let th = keys.thread(thread_id);
        pipe.expire(&th, resumable_ttl).ignore();
        bufs.refreshed.remove(&th);
    }
    for r in runs {
        let mut notice = json!({"thread_id": r.thread, "instance": instance, "batch": batch_no, "done": r.finished.is_some(), "upto": bufs.top});
        if let Some(output) = r.finished
            && serde_json::to_vec(output).is_ok_and(|b| b.len() <= END_OUTPUT_MAX_BYTES)
        {
            notice["output"] = output.clone();
        }
        // the run's entries ride along (the followers take them from here): a logged run's up to
        // CARRY_MAX_BYTES (past that they are read from the log), a non-resumable run's always
        if !r.run.is_empty() && (!r.logged || r.bytes <= CARRY_MAX_BYTES) {
            notice["prev"] = json!(r.prev);
            notice["logged"] = json!(r.logged);
            notice["entries"] = json!(r.entries);
        } else if r.run.is_empty() && !r.entries.is_empty() {
            notice["prev"] = json!(-1);
            notice["logged"] = json!(false);
            notice["entries"] = json!(r.entries);
        }
        // thread-only events (no run) notify on the thread's own name
        let ch = if r.run.is_empty() { keys.channel(&format!("thread-events:{}", r.thread)) } else { keys.channel_run(&r.run) };
        pipe.publish(ch, notice.to_string()).ignore();
    }
    // at least once: a retried pipeline may publish a notice again (a logged run's readers find
    // nothing new, a non-resumable run's carried events show again)
    let written = retried!(pipe.query_async::<()>(&mut conn.clone()).await);
    crate::metrics::STREAM_PUBLISH_LATENCY.observe(publish_start.elapsed().as_secs_f64());
    if let Err(e) = written {
        tracing::error!(error = %e, events = batch.len(), "stream log write to redis failed; events dropped (runs stop streaming)");
        lose(batch, stopped);
        return;
    }
    let mut seqs = seqs.into_iter();
    for w in batch {
        match w {
            Write::Event { ev, replay, written, .. } => {
                let logged = if replay { with_id(ev, log_id(seqs.next().expect("a sequence per kept entry"))) } else { ev };
                if let Some(w) = written {
                    w.done(Some(logged));
                }
            }
            // finished runs leave the set (their ids are not reused)
            Write::Done { run_id, .. } => {
                stopped.remove(&run_id);
            }
            Write::Flush(_) => {}
        }
    }
}

fn with_id(ev: Arc<SseEvent>, id: String) -> Arc<SseEvent> {
    match Arc::try_unwrap(ev) {
        Ok(mut e) => {
            e.id = id;
            Arc::new(e)
        }
        Err(ev) => Arc::new(SseEvent { id, event: ev.event.clone(), data: ev.data.clone(), resumable: ev.resumable }),
    }
}

/// PUBLISH within `within` (retried while the connection reconnects); a notice that cannot
/// be sent is logged and given up.
async fn publish(conn: &mut redis::aio::ConnectionManager, channel: String, payload: String, within: Duration) {
    let attempt = async {
        let mut delay = Duration::from_millis(50);
        loop {
            match conn.publish::<_, _, ()>(&channel, &payload).await {
                Ok(()) => return,
                Err(e) => {
                    tracing::debug!(error = %e, channel, "redis publish failed; retrying");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_millis(500));
                }
            }
        }
    };
    if tokio::time::timeout(within, attempt).await.is_err() {
        tracing::warn!(channel, "redis publish gave up (redis unavailable)");
    }
}

/// A buffer's entries after a reader's place, in one step (KEYS[1] the buffer; ARGV[1] the list
/// index of the last entry the reader read, -1 for none, ARGV[2] that entry, ARGV[3]
/// [`REPLAY_MAX_EVENTS`]): from there while that entry is still at that index; from where a trim
/// moved it otherwise (`LPOS`, Redis ≥ 6.0.6); from the start of the last ARGV[3] entries when it
/// is gone or the reader has none. Never more than the last ARGV[3], as a whole read. Returns
/// {index of the first entry returned, entries}.
const TAIL: &str = "local key, at, last, max = KEYS[1], tonumber(ARGV[1]), ARGV[2], tonumber(ARGV[3])
local n = redis.call('LLEN', key)
local from = 0
if at >= 0 then
  if redis.call('LINDEX', key, at) == last then
    from = at + 1
  else
    local p = redis.pcall('LPOS', key, last)
    if type(p) == 'number' then from = p + 1 end
  end
end
if from < n - max then from = n - max end
return {from, redis.call('LRANGE', key, from, -1)}";

/// The sequence an entry starts with, as [`APPEND`] and [`with_seq`] write it (0: none).
fn seq_of(raw: &str) -> i64 {
    raw.strip_prefix("{\"seq\":").and_then(|r| r.split(',').next()).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Buffer entries as (run id, instance, logged event); a logged entry repeated (a notice sent
/// again) dropped, as Aegra's replay drops adjacent ones.
fn entries(raw: Vec<String>) -> Vec<(String, String, LoggedEvent)> {
    let mut out: Vec<(String, String, LoggedEvent)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for r in raw {
        let Ok(mut v) = serde_json::from_str::<Value>(&r) else { continue };
        let seq = v.get("seq").and_then(Value::as_i64).unwrap_or(0);
        // (a published-only entry has no sequence: 0)
        if seq > 0 && !seen.insert(seq) {
            continue;
        }
        // taken out of the parsed entry, not copied (an event's data is most of it)
        let mut s = |k: &str| match v.get_mut(k).map(Value::take) {
            Some(Value::String(s)) => s,
            _ => String::new(),
        };
        // a kept entry's id is its place in the log; a published-only one's, its writer's
        let (id, run_id, instance) = (if seq > 0 { log_id(seq) } else { s("event_id") }, s("run_id"), s("instance"));
        let mut p = v.get_mut("payload").map(Value::take).unwrap_or(Value::Null);
        let event = match p.get_mut("event").map(Value::take) {
            Some(Value::String(e)) => e,
            _ => String::new(),
        };
        let data = p.get_mut("data").map(Value::take).unwrap_or(Value::Null);
        let resumable = seq > 0 && v.get("resumable") != Some(&Value::Bool(false));
        out.push((run_id, instance, (seq, Arc::new(SseEvent { id, event, data, resumable }))));
    }
    out
}

impl RedisCluster {
    /// The entries of buffer `key` after `cursor` that are past its sequence ([`TAIL`]: only
    /// those appended since its last read are sent and parsed) and not past `upto`, the cursor
    /// placed on the last entry taken.
    async fn tail(&self, key: String, cursor: &mut Cursor, upto: i64) -> Result<Vec<(String, String, LoggedEvent)>, String> {
        let (at, last) = cursor.at.clone().unwrap_or((-1, String::new()));
        let mut cmd = redis::cmd("EVAL");
        cmd.arg(TAIL).arg(1).arg(key).arg(at).arg(last).arg(REPLAY_MAX_EVENTS);
        let (from, mut raw) = cmd.query_async::<(i64, Vec<String>)>(&mut self.conn.clone()).await.map_err(|e| e.to_string())?;
        if let Some(past) = raw.iter().position(|r| seq_of(r) > upto) {
            raw.truncate(past);
        }
        if let Some(l) = raw.last() {
            cursor.at = Some((from + raw.len() as i64 - 1, l.clone()));
        }
        let after = cursor.after;
        Ok(entries(raw).into_iter().filter(|(_, _, (seq, _))| *seq > after).collect())
    }
}

#[async_trait]
impl Cluster for RedisCluster {
    fn instance_id(&self) -> &str {
        &self.id
    }

    fn lease(&self) -> Duration {
        self.lease
    }

    fn append(&self, run_id: &str, thread_id: &str, ev: Arc<SseEvent>, replay: bool, written: Option<Written>) {
        let _ = self.tx.send(Write::Event { run_id: run_id.into(), thread_id: thread_id.into(), ev, replay, written });
    }

    fn finish(&self, run_id: &str, thread_id: &str, output: Value, resumable: bool) {
        let _ = self.tx.send(Write::Done { run_id: run_id.into(), thread_id: thread_id.into(), output, resumable });
    }

    async fn flush(&self) {
        let (ack, done) = tokio::sync::oneshot::channel();
        if self.tx.send(Write::Flush(ack)).is_ok() {
            let _ = done.await;
        }
    }

    async fn read_run(&self, run_id: &str, cursor: &mut Cursor) -> Result<(Vec<LoggedEvent>, Option<Value>), String> {
        let evs: Vec<LoggedEvent> = self.tail(self.keys.cache(run_id), cursor, i64::MAX).await?.into_iter().map(|(_, _, e)| e).collect();
        if let Some((seq, _)) = evs.last() {
            cursor.after = *seq;
        }
        Ok((evs, None))
    }

    fn logs(&self, resumable: bool) -> bool {
        resumable
    }

    fn announces_end(&self) -> bool {
        true
    }

    fn take_carried(&self, carried: &Carried, cursor: &mut Cursor) -> Option<Vec<LoggedEvent>> {
        // a non-resumable run's: nothing else has them, the cursor (into the log) stays
        if !carried.logged {
            return Some(entries(carried.raw.clone()).into_iter().map(|(_, _, e)| e).collect());
        }
        if carried.prev != cursor.after {
            return None;
        }
        if let Some(last) = carried.raw.last() {
            // the entries follow the last one read; a trim since then moved them, which the
            // next log read finds (`TAIL` checks the entry at the index before using it)
            let at = cursor.at.as_ref().map_or(-1, |(i, _)| *i) + carried.raw.len() as i64;
            cursor.at = Some((at, last.clone()));
        }
        let evs: Vec<LoggedEvent> = entries(carried.raw.clone()).into_iter().map(|(_, _, e)| e).collect();
        if let Some((seq, _)) = evs.last() {
            cursor.after = *seq;
        }
        Some(evs)
    }

    async fn read_output(&self, _: &str) -> Option<Value> {
        None
    }

    async fn read_thread(&self, thread_id: &str, cursor: &mut Cursor, upto: i64) -> Result<Vec<(String, LoggedEvent)>, String> {
        let evs = self.tail(self.keys.thread(thread_id), cursor, upto).await?;
        let out: Vec<(String, LoggedEvent)> = evs.into_iter().map(|(run, _, e)| (run, e)).collect();
        if let Some((_, (seq, _))) = out.last() {
            cursor.after = *seq;
        }
        Ok(out)
    }

    async fn thread_log(&self, thread_id: &str) -> Result<Vec<Arc<SseEvent>>, String> {
        let raw: Vec<String> = self.conn.clone().lrange(self.keys.thread(thread_id), -REPLAY_MAX_EVENTS, -1).await.map_err(|e| e.to_string())?;
        Ok(entries(raw).into_iter().map(|(_, _, (_, e))| e).filter(|e| e.resumable).collect())
    }

    async fn head(&self) -> i64 {
        let mut c = self.conn.clone();
        c.get::<_, Option<i64>>(self.keys.seq()).await.ok().flatten().unwrap_or(0)
    }

    fn subscribe(&self) -> broadcast::Receiver<Notice> {
        self.notices.subscribe()
    }

    async fn cancel(&self, run_id: &str, action: &str, reason: &str) {
        let mut c = self.conn.clone();
        // Aegra's cancel command, with the reason the API reports
        let payload = json!({"run_id": run_id, "action": action, "reason": reason}).to_string();
        publish(&mut c, self.keys.channel("cancel"), payload, CANCEL_TIMEOUT).await;
    }

    async fn catch_up(&self) -> bool {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg("return redis.call('PUBLISH', KEYS[1], redis.call('GET', KEYS[2]) or '0')").arg(2).arg(self.keys.caught_up(&self.id)).arg(self.keys.seq());
        tokio::time::timeout(NOTIFY_TIMEOUT, cmd.query_async::<i64>(&mut self.conn.clone())).await.is_ok_and(|r| r.is_ok())
    }

    async fn mark(&self, token: u64) -> Option<i64> {
        let mut cmd = redis::cmd("EVAL");
        cmd.arg("local head = tonumber(redis.call('GET', KEYS[2]) or '0') redis.call('PUBLISH', KEYS[1], ARGV[1] .. ':' .. head) return head").arg(2).arg(self.keys.marked(&self.id)).arg(self.keys.seq()).arg(token);
        tokio::time::timeout(NOTIFY_TIMEOUT, cmd.query_async::<i64>(&mut self.conn.clone())).await.ok()?.ok()
    }

    async fn run_done(&self, thread_id: &str) {
        let mut c = self.conn.clone();
        let payload = json!({"thread_id": thread_id}).to_string();
        publish(&mut c, self.keys.channel("run_done"), payload, NOTIFY_TIMEOUT).await;
    }

    async fn run_queued(&self, thread_id: &str) {
        let mut c = self.conn.clone();
        let payload = json!({"thread_id": thread_id, "queued": true}).to_string();
        publish(&mut c, self.keys.channel("run_done"), payload, NOTIFY_TIMEOUT).await;
    }

    async fn ping(&self) -> (&'static str, Result<(), String>) {
        // A one-shot connection rather than `self.conn`: a `ConnectionManager` in the middle of
        // its own reconnect retries makes every command — including this PING — wait on the
        // shared reconnect future, so the health check would keep failing until that attempt
        // ends even once the server answers again. A fresh connection simply succeeds as soon
        // as Redis is reachable.
        let r = match self.client.get_multiplexed_async_connection().await {
            Ok(mut c) => redis::cmd("PING").query_async::<String>(&mut c).await.map(drop).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        ("redis", r)
    }

    async fn sweep(&self, _: Duration, resumable_retention: Duration) {
        // buffers expire on their own (TTLs refreshed as they are written, as Aegra's)
        self.retention.resumable.store(resumable_retention.as_secs().max(1), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Instant;

    /// A disposable Redis container (`LGS_TEST_REDIS_IMAGE`, e.g. `redis:6`), removed on drop.
    struct Container {
        name: String,
        port: u16,
    }

    impl Container {
        fn start(image: &str) -> Container {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let name = format!("lgs-test-redis-{}", uuid::Uuid::new_v4().simple());
            let ok = Command::new("docker")
                .args(["run", "-d", "--name", &name, "-p", &format!("127.0.0.1:{port}:6379"), image, "redis-server", "--save", "", "--appendonly", "no"])
                .status()
                .is_ok_and(|s| s.success());
            assert!(ok, "docker run {image}");
            Container { name, port }
        }
        fn docker(&self, args: &[&str]) {
            let ok = Command::new("docker").args(args).arg(&self.name).status().is_ok_and(|s| s.success());
            assert!(ok, "docker {args:?} {}", self.name);
        }
        fn uri(&self) -> String {
            format!("redis://127.0.0.1:{}/0", self.port)
        }
        /// Until a fresh connection answers PING (the server is back).
        async fn ready(&self) {
            let client = redis::Client::open(self.uri()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Ok(mut c) = client.get_multiplexed_async_connection().await
                    && redis::cmd("PING").query_async::<String>(&mut c).await.is_ok()
                {
                    return;
                }
                assert!(Instant::now() < deadline, "redis did not come up");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            let _ = Command::new("docker").args(["rm", "-f", &self.name]).output();
        }
    }

    fn ev(i: usize) -> Arc<SseEvent> {
        Arc::new(SseEvent { id: format!("{}-{i}", 1_700_000_000_000u64 + i as u64), event: "values".into(), data: json!({"i": i}), resumable: true })
    }

    /// Bytes Redis has sent to its clients so far (`INFO stats` `total_net_output_bytes`).
    async fn sent_bytes(redis: &Container) -> u64 {
        let mut c = redis::Client::open(redis.uri()).unwrap().get_multiplexed_async_connection().await.unwrap();
        let info: String = redis::cmd("INFO").arg("stats").query_async(&mut c).await.unwrap();
        info.lines().find_map(|l| l.strip_prefix("total_net_output_bytes:")).and_then(|v| v.trim().parse().ok()).unwrap()
    }

    /// The event ids' indexes (`ev`), in order.
    fn indexes<'a>(evs: impl IntoIterator<Item = &'a LoggedEvent>) -> Vec<usize> {
        evs.into_iter().map(|(_, e)| e.data["i"].as_u64().unwrap() as usize).collect()
    }

    /// A stream follower (the split mode's API following a run its worker executes, one read per
    /// notice) is sent each logged entry about once: the log's traffic grows with the run's
    /// events, not with their square (the API re-read the whole list per notice: 1.3 s of CPU
    /// per 200-token streamed run). The same for a thread-stream relay on another instance.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test following_a_log`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn following_a_log_reads_each_entry_once() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker = RedisCluster::connect(&redis.uri(), "postgres://test/follow").await.unwrap();
        let api = RedisCluster::connect(&redis.uri(), "postgres://test/follow").await.unwrap();
        let (run, thread) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        const N: usize = 1000;
        let (mut run_cur, mut thread_cur) = (Cursor::start(), Cursor::after(api.head().await));
        let (mut got, mut relayed) = (Vec::new(), Vec::new());
        let before = sent_bytes(&redis).await;
        for i in 0..N {
            worker.append(&run, &thread, ev(i), true, None);
            worker.flush().await;
            got.extend(api.read_run(&run, &mut run_cur).await.unwrap().0);
            relayed.extend(api.read_thread(&thread, &mut thread_cur, i64::MAX).await.unwrap().into_iter().map(|(_, e)| e));
            // a read with nothing new sends nothing again
            assert!(api.read_run(&run, &mut run_cur).await.unwrap().0.is_empty());
        }
        let sent = sent_bytes(&redis).await - before;
        assert_eq!(indexes(&got), (0..N).collect::<Vec<_>>(), "the run's events, each once, in order");
        assert_eq!(indexes(&relayed), (0..N).collect::<Vec<_>>(), "the thread's events, each once, in order");
        // an entry is ~200 bytes, sent once per reader, plus a notice and the writer's replies;
        // re-reading the list per notice sends ~N²/2 entries per reader (≈ 100 MB here)
        eprintln!("redis sent {sent} bytes for {N} events followed by a run and a thread reader");
        assert!(sent < (N * 2048) as u64, "redis sent {sent} bytes for {N} events: readers re-read the log");
    }

    /// Commands Redis has processed so far (`INFO stats` `total_commands_processed`, the
    /// benchmark's "Redis commands per run"; script-internal commands included), read over one
    /// connection (a new one adds its `CLIENT SETINFO`s): each read counts one (its `INFO`).
    struct Counter(redis::aio::MultiplexedConnection);

    impl Counter {
        async fn new(redis: &Container) -> Counter {
            Counter(redis::Client::open(redis.uri()).unwrap().get_multiplexed_async_connection().await.unwrap())
        }
        async fn read(&mut self) -> i64 {
            let info: String = redis::cmd("INFO").arg("stats").query_async(&mut self.0).await.unwrap();
            info.lines().find_map(|l| l.strip_prefix("total_commands_processed:")).and_then(|v| v.trim().parse().ok()).unwrap()
        }
    }

    /// Until `c`'s subscription, made in the background, takes the notices of its own writes.
    async fn subscribed(c: &dyn Cluster) {
        let mut rx = c.subscribe();
        let warm = uuid::Uuid::new_v4().to_string();
        let up = async {
            loop {
                c.append("", &warm, ev(0), true, None);
                c.flush().await;
                let notice = async {
                    while let Ok(n) = rx.recv().await {
                        if n.payload["thread_id"] == warm.as_str() {
                            return;
                        }
                    }
                };
                if tokio::time::timeout(Duration::from_millis(200), notice).await.is_ok() {
                    return;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), up).await.expect("subscribed");
    }

    /// The next `lgs_stream` notice of `run_id`.
    async fn notice_of(rx: &mut broadcast::Receiver<Notice>, run_id: &str) -> Notice {
        loop {
            let n = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("a notice").unwrap();
            if n.channel == "lgs_stream" && n.payload["run_id"] == run_id {
                return n;
            }
        }
    }

    /// A follower of a run on another instance (the split mode's API streaming a run its worker
    /// executes) takes the run's events from the notices, without reading the log; a missed
    /// notice makes the next one not follow its cursor, and one log read catches up. Per event
    /// written (alone in its batch) and followed, Redis processes the writer's append script and
    /// its notice: `EVAL`, `TIME`, `INCRBY`, `SET` (the sequence is behind the clock in every new
    /// millisecond), two `RPUSH`, the writer's `SET`, `PUBLISH`. Upstream's resumable run runs a
    /// script per event: `EVALSHA`, `XADD`, `TIME`, `XTRIM`, `EXPIRE`, `PUBLISH`. Public phase 1
    /// measured 15.5 commands per event (3,351 per 217-event run) when the follower read the log
    /// twice per notice.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test notices_carry`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notices_carry_the_runs_entries() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker = RedisCluster::connect(&redis.uri(), "postgres://test/carry").await.unwrap();
        let api = RedisCluster::connect(&redis.uri(), "postgres://test/carry").await.unwrap();
        let mut rx = api.subscribe();
        // the API's subscription is up once a notice reaches it
        let thread = uuid::Uuid::new_v4().to_string();
        let warm = uuid::Uuid::new_v4().to_string();
        let up = async {
            loop {
                worker.append(&warm, &thread, ev(0), true, None);
                worker.flush().await;
                if let Ok(n) = tokio::time::timeout(Duration::from_millis(200), notice_of(&mut rx, &warm)).await {
                    return n;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), up).await.expect("subscribed");

        let run = uuid::Uuid::new_v4().to_string();
        const N: usize = 200;
        const MISSED: usize = 100;
        let mut cur = Cursor::start();
        let (mut got, mut reads) = (Vec::new(), 0);
        let mut counter = Counter::new(&redis).await;
        let before = counter.read().await;
        for i in 0..N {
            worker.append(&run, &thread, ev(i), true, None);
            worker.flush().await;
            let n = notice_of(&mut rx, &run).await;
            if i == MISSED {
                continue;
            }
            match n.carried.as_deref().and_then(|c| api.take_carried(c, &mut cur)) {
                Some(evs) => got.extend(evs),
                None => {
                    reads += 1;
                    got.extend(api.read_run(&run, &mut cur).await.unwrap().0);
                }
            }
        }
        worker.finish(&run, &thread, json!({"ok": 1}), true);
        worker.flush().await;
        let end = notice_of(&mut rx, &run).await;
        assert_eq!(end.payload["done"], true);
        assert_eq!(end.carried.as_deref().and_then(|c| api.take_carried(c, &mut cur)).map(|e| e.len()), Some(0), "the end follows the last event");
        let used = counter.read().await - before - 1;
        assert_eq!(indexes(&got), (0..N).collect::<Vec<_>>(), "every event once, in order");
        assert_eq!(reads, 1, "one log read, after the missed notice");
        eprintln!("redis processed {used} commands for {N} events written and followed");
        assert!(used <= (N * 8 + 20) as i64, "{used} commands for {N} events (> 8 per event)");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn relayed_events_keep_whether_they_are_resumable() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker = RedisCluster::connect(&redis.uri(), "postgres://test/relay").await.unwrap();
        let api = RedisCluster::connect(&redis.uri(), "postgres://test/relay").await.unwrap();
        let mut rx = api.subscribe();
        let thread = uuid::Uuid::new_v4().to_string();
        let mut thread_cur = Cursor::after(api.head().await);
        let (resumable_run, plain_run) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let event = |i: usize, resumable: bool| {
            let e = ev(i);
            Arc::new(SseEvent { id: e.id.clone(), event: e.event.clone(), data: e.data.clone(), resumable })
        };
        let up = async {
            loop {
                worker.append(&plain_run, &thread, event(1, false), false, None);
                worker.flush().await;
                if let Ok(n) = tokio::time::timeout(Duration::from_millis(200), notice_of(&mut rx, &plain_run)).await {
                    return n;
                }
            }
        };
        let carried = tokio::time::timeout(Duration::from_secs(10), up).await.expect("subscribed");
        let carried = api.take_carried(carried.carried.as_deref().expect("carried"), &mut Cursor::start()).unwrap();
        assert!(carried.iter().all(|(_, e)| !e.resumable), "a non-resumable run's events");
        worker.append(&resumable_run, &thread, event(0, true), true, None);
        worker.append("", &thread, event(2, false), true, None);
        worker.append("", &thread, event(3, true), true, None);
        worker.flush().await;
        let logged: Vec<(usize, bool)> = api.read_thread(&thread, &mut thread_cur, i64::MAX).await.unwrap().into_iter().map(|(_, (_, e))| (e.data["i"].as_u64().unwrap() as usize, e.resumable)).collect();
        assert_eq!(logged, [(0, true), (2, false), (3, true)]);
    }

    /// A non-resumable run's events (`stream_resumable` false, the default) are only published,
    /// as upstream's (langgraph-api 0.18.3 production image, 2026-11-27: one `PUBLISH` per
    /// event, no stored stream): one command per write, nothing stored, a follower takes them
    /// from the notices (also after one it missed: nothing to read them from, as upstream's
    /// pub/sub), the log has none of them, and the run's output is kept for `/join` and `/wait`.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test non_resumable`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_non_resumable_runs_events_are_only_published() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker = RedisCluster::connect(&redis.uri(), "postgres://test/published").await.unwrap();
        let api = RedisCluster::connect(&redis.uri(), "postgres://test/published").await.unwrap();
        let mut rx = api.subscribe();
        let thread = uuid::Uuid::new_v4().to_string();
        let warm = uuid::Uuid::new_v4().to_string();
        let up = async {
            loop {
                worker.append(&warm, &thread, ev(0), false, None);
                worker.flush().await;
                if let Ok(n) = tokio::time::timeout(Duration::from_millis(200), notice_of(&mut rx, &warm)).await {
                    return n;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), up).await.expect("subscribed");

        let run = uuid::Uuid::new_v4().to_string();
        const N: usize = 100;
        const MISSED: usize = 50;
        let mut got = Vec::new();
        let mut counter = Counter::new(&redis).await;
        let before = counter.read().await;
        for i in 0..N {
            worker.append(&run, &thread, ev(i), false, None);
            worker.flush().await;
            let n = notice_of(&mut rx, &run).await;
            if i == MISSED {
                continue;
            }
            got.extend(n.carried.as_deref().and_then(|c| api.take_carried(c, &mut Cursor::start())).expect("carried"));
        }
        worker.finish(&run, &thread, json!({"ok": 1}), false);
        worker.flush().await;
        let end = notice_of(&mut rx, &run).await;
        assert_eq!((&end.payload["done"], &end.payload["output"]), (&json!(true), &json!({"ok": 1})), "the end notice carries the output");
        let used = counter.read().await - before - 1;
        let expected: Vec<usize> = (0..N).filter(|i| *i != MISSED).collect();
        assert_eq!(indexes(&got), expected, "the published events, in order; the missed one is gone");
        let mut c = api.conn.clone();
        let (cache, thread_buf): (i64, i64) = (c.llen(api.keys.cache(&run)).await.unwrap(), c.llen(api.keys.thread(&thread)).await.unwrap());
        assert_eq!((cache, thread_buf), (0, 0), "nothing stored");
        let (keys, (evs, done)): (Vec<String>, _) = (c.keys("*").await.unwrap(), api.read_run(&run, &mut Cursor::start()).await.unwrap());
        assert_eq!((evs.len(), done), (0, None), "nothing of the run stored, its output neither");
        assert!(!keys.iter().any(|k| k.contains(&run)), "a key of the run: {keys:?}");
        eprintln!("redis processed {used} commands for {N} published events and the run's end");
        // a PUBLISH per write, the end's included
        assert_eq!(used, (N + 1) as i64, "{used} commands for {N} published events and the end");
        for resumable in [false, true] {
            let big = uuid::Uuid::new_v4().to_string();
            worker.finish(&big, &thread, json!({"blob": "x".repeat(END_OUTPUT_MAX_BYTES)}), resumable);
            worker.flush().await;
            let end = notice_of(&mut rx, &big).await;
            assert_eq!((&end.payload["done"], &end.payload["output"]), (&json!(true), &Value::Null), "resumable {resumable}");
        }
    }

    /// A reader resumes after the events it has (a `Last-Event-ID` / `after` resume, a
    /// follower's next read), also when the writer trimmed the list to its last
    /// [`REPLAY_MAX_EVENTS`] in between (entries move to lower indexes), and without being sent
    /// the whole list again.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test resume_after`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_after_n_events_and_trims() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c = RedisCluster::connect(&redis.uri(), "postgres://test/resume").await.unwrap();
        let (run, thread) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let max = REPLAY_MAX_EVENTS as usize;
        let first = max - 100;
        for i in 0..first {
            c.append(&run, &thread, ev(i), true, None);
        }
        c.flush().await;
        let all = c.read_run(&run, &mut Cursor::start()).await.unwrap().0;
        assert_eq!(indexes(&all), (0..first).collect::<Vec<_>>());

        // a resume after the N-th event (a fresh reader: only its sequence) gets the rest
        let n = 1234;
        let mut resumed = Cursor::after(all[n - 1].0);
        assert_eq!(indexes(&c.read_run(&run, &mut resumed).await.unwrap().0), (n..first).collect::<Vec<_>>());

        // a follower with all of them; then the list goes over its size and is trimmed
        let mut follower = Cursor::start();
        assert_eq!(c.read_run(&run, &mut follower).await.unwrap().0.len(), first);
        for chunk in [first..first + 100, first + 100..first + 200, first + 200..first + 300] {
            for i in chunk {
                c.append(&run, &thread, ev(i), true, None);
            }
            c.flush().await;
        }
        let len: i64 = c.conn.clone().llen(c.keys.cache(&run)).await.unwrap();
        assert!((len as usize) < first + 300, "the list was trimmed ({len} entries)");
        let before = sent_bytes(&redis).await;
        let rest = c.read_run(&run, &mut follower).await.unwrap().0;
        let sent = sent_bytes(&redis).await - before;
        assert_eq!(indexes(&rest), (first..first + 300).collect::<Vec<_>>(), "the follower's next read: what was appended, nothing lost or repeated");
        assert!(sent < 300 * 1024, "the follower was sent {sent} bytes for 300 new entries (the whole list again?)");
        assert!(c.read_run(&run, &mut follower).await.unwrap().0.is_empty());

        // `after` resumes still see the last REPLAY_MAX_EVENTS only, as a whole read
        let tail = c.read_run(&run, &mut Cursor::start()).await.unwrap().0;
        assert_eq!(tail.len(), len as usize);
        assert_eq!(indexes(&tail).last(), Some(&(first + 299)));
    }

    /// Until `run_id`'s log has `n` events, or `within` passed (time taken).
    async fn logged(c: &RedisCluster, run_id: &str, n: usize, within: Duration) -> Result<Duration, String> {
        let t = Instant::now();
        loop {
            if let Ok(Ok((evs, _))) = tokio::time::timeout(within, c.read_run(run_id, &mut Cursor::start())).await
                && evs.len() == n
            {
                return Ok(t.elapsed());
            }
            if t.elapsed() >= within {
                return Err(format!("run {run_id}: not logged within {within:?}"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A Redis restart (down a few seconds, back empty — no persistence, as the production
    /// compose stack's Redis) does not stall the shared connection: a run finishing right after
    /// it is logged, and its `run_done` published, within seconds — not after the connection
    /// manager's reconnect backoff (redis-rs 0.32 sleeps 1–2 s, then 60–120 s, between attempts;
    /// the soak saw webhooks 119 s late and finished runs replaying no events).
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test redis_restart`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redis_restart_does_not_stall_the_log() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c = RedisCluster::connect(&redis.uri(), "postgres://test/redis-restart").await.unwrap();
        let thread = uuid::Uuid::new_v4().to_string();

        // before the fault: written and read back at once
        let run1 = uuid::Uuid::new_v4().to_string();
        for i in 0..3 {
            c.append(&run1, &thread, ev(i), true, None);
        }
        c.finish(&run1, &thread, json!({"ok": 1}), true);
        logged(&c, &run1, 3, Duration::from_secs(5)).await.unwrap();

        // the fault: Redis stops for 3 s (past the manager's first reconnect attempts) and
        // comes back empty
        redis.docker(&["stop", "-t", "0"]);
        let _ = tokio::time::timeout(Duration::from_secs(5), c.head()).await; // the loss is noticed
        tokio::time::sleep(Duration::from_secs(3)).await;
        redis.docker(&["start"]);
        redis.ready().await;
        let back = Instant::now();

        // a run finishing now: `run_done` (the webhook waits on it) and its log
        let t = Instant::now();
        let published = tokio::time::timeout(Duration::from_secs(30), c.run_done(&thread)).await;
        let run_done_took = t.elapsed();
        let run2 = uuid::Uuid::new_v4().to_string();
        for i in 0..5 {
            c.append(&run2, &thread, ev(10 + i), true, None);
        }
        c.finish(&run2, &thread, json!({"ok": 2}), true);
        let log = logged(&c, &run2, 5, Duration::from_secs(30)).await;
        eprintln!("after the restart: run_done {run_done_took:?} ({}), run logged {log:?}", if published.is_ok() { "returned" } else { "timed out" });
        assert!(published.is_ok() && run_done_took < Duration::from_secs(10), "run_done blocked {run_done_took:?} after Redis came back");
        let log = log.unwrap();
        assert!(log < Duration::from_secs(10), "run logged {log:?} after Redis came back");
        assert!(back.elapsed() < Duration::from_secs(20));

        // `flush`: once it returns, the run's events are readable (its status is recorded after it)
        let run3 = uuid::Uuid::new_v4().to_string();
        for i in 0..4 {
            c.append(&run3, &thread, ev(20 + i), true, None);
        }
        tokio::time::timeout(Duration::from_secs(10), c.flush()).await.expect("flush");
        let (evs, done) = c.read_run(&run3, &mut Cursor::start()).await.unwrap();
        assert_eq!((evs.len(), done.is_none()), (4, true), "events written before flush returned; no output yet");
    }

    /// A batch given up while Redis is down (past [`WRITE_RETRY`]) stops streaming its runs only:
    /// the thread-only events (state updates, a run's `run_done` on the thread stream) the
    /// instance writes once Redis is back still reach the thread's log. Takes about a minute.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test a_given_up_batch`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_given_up_batch_stops_only_its_runs() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c = RedisCluster::connect(&redis.uri(), "postgres://test/give-up").await.unwrap();
        let api = RedisCluster::connect(&redis.uri(), "postgres://test/give-up").await.unwrap();
        let (run, thread) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());

        redis.docker(&["stop", "-t", "0"]);
        c.append(&run, &thread, ev(0), true, None);
        c.append("", &thread, ev(1), true, None);
        tokio::time::timeout(2 * WRITE_RETRY + Duration::from_secs(60), c.flush()).await.expect("given up, in one batch or two");
        redis.docker(&["start"]);
        redis.ready().await;

        c.append(&run, &thread, ev(2), true, None);
        c.append("", &thread, ev(3), true, None);
        tokio::time::timeout(Duration::from_secs(30), c.flush()).await.expect("written");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut shown = Vec::new();
        while shown.is_empty() && Instant::now() < deadline {
            shown = api.read_thread(&thread, &mut Cursor::start(), i64::MAX).await.unwrap_or_default();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(indexes(shown.iter().map(|(_, e)| e)), vec![3], "the thread's events after Redis came back");
        assert!(api.read_run(&run, &mut Cursor::start()).await.unwrap().0.is_empty(), "the given-up run stays stopped");
    }

    /// A given-up batch leaves no run stopped that has ended: one that ends in the batch, or a
    /// stopped one whose end is given up later. Takes about two minutes.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test a_given_up_end`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_given_up_end_leaves_no_stopped_run() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let client = redis::Client::open(redis.uri()).unwrap();
        let conn = redis::aio::ConnectionManager::new_with_config(client, manager_config(Duration::from_secs(10))).await.unwrap();
        let keys = Keys { prefix: "lg:run:".into() };
        let retention = Retention { resumable: AtomicU64::new(120) };
        let (mut stopped, mut bufs) = (std::collections::HashSet::new(), Buffers::default());
        let (thread, ended, open) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let event = |run: &str, i| Write::Event { run_id: run.into(), thread_id: thread.clone(), ev: ev(i), replay: true, written: None };
        let done = |run: &str| Write::Done { run_id: run.into(), thread_id: thread.clone(), output: json!({}), resumable: true };
        redis.docker(&["stop", "-t", "0"]);

        let batch = vec![event(&ended, 0), done(&ended), event(&open, 1), event("", 2)];
        write_batch(&conn, &keys, batch, 1, "test", &retention, &mut stopped, &mut bufs, std::time::Instant::now()).await;
        assert_eq!(stopped, [open.clone()].into(), "only the run still going stops");

        write_batch(&conn, &keys, vec![event(&open, 3), done(&open)], 2, "test", &retention, &mut stopped, &mut bufs, std::time::Instant::now()).await;
        assert!(stopped.is_empty(), "the stopped run ended: {stopped:?}");
    }

    /// The instance executing a run shows its live streams only events already in the shared
    /// log (soak90-enc-final rs-915d69adcb: api3 sent an event of attempt 1 to its client and
    /// was killed before its log writer wrote it; the client's stream, resumed on api1, then
    /// had one event the run's full replay lacked). Upstream's client receives only what went
    /// through Redis: the worker's `Runs.Stream.publish` goes to the core, and the API's
    /// `Runs.Stream.join` yields the core's events with their Redis Streams entry ids.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test live_stream_shows_only_logged`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_stream_shows_only_logged_events() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/live-log").await.unwrap());
        let runs = Arc::new(crate::runs::RunManager::new(Some(c.clone()), Duration::from_secs(120)));
        let (run, thread) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let h = runs.new_handle(&run, &thread, true);
        subscribed(&*c).await;
        let relay = relaying(&runs, &c);
        let mut hub = runs.subscribe_thread(&thread).await;
        let mut live = Box::pin(h.subscribe(0));
        let in_log = |id: String| {
            let c = c.clone();
            let run = run.clone();
            async move { c.read_run(&run, &mut Cursor::start()).await.unwrap().0.iter().any(|(_, e)| e.id == id) }
        };

        // an event seen live is in the log at that moment, on the run's stream and the thread's
        h.push("values".into(), json!({"i": 0}));
        let first = tokio::time::timeout(Duration::from_secs(5), live.next()).await.expect("first event shown").unwrap();
        assert!(in_log(first.id.clone()).await, "live event {} not in the shared log", first.id);
        let hub_first = tokio::time::timeout(Duration::from_secs(5), hub.recv()).await.expect("thread stream event").unwrap();
        assert_eq!(hub_first.ev.id, first.id);

        // the log writer cannot write (Redis frozen): the next event is not shown yet — a crash
        // now would leave the client with an event no replay has
        redis.docker(&["pause"]);
        h.push("values".into(), json!({"i": 1}));
        let shown = tokio::time::timeout(Duration::from_millis(700), live.next()).await.map(|e| e.map(|e| e.id.clone()));
        let hub_shown = tokio::time::timeout(Duration::from_millis(100), hub.recv()).await.map(|e| e.map(|e| e.ev.id.clone()).ok());
        redis.docker(&["unpause"]);
        assert!(shown.is_err(), "event {:?} shown live before the shared log had it", shown);
        assert!(hub_shown.is_err(), "event {:?} relayed on the thread stream before the shared log had it", hub_shown);

        // once written it is shown, and it is in the log
        let second = tokio::time::timeout(Duration::from_secs(15), live.next()).await.expect("event shown once logged").unwrap();
        assert!(in_log(second.id.clone()).await, "live event {} not in the shared log", second.id);
        let hub_second = tokio::time::timeout(Duration::from_secs(5), hub.recv()).await.expect("thread stream event").unwrap();
        assert_eq!(hub_second.ev.id, second.id);

        // the cost: push → shown, one event at a time (a write to Redis per event)
        let mut took = Vec::new();
        for i in 0..300 {
            let t = Instant::now();
            h.push("values".into(), json!({"i": 100 + i}));
            tokio::time::timeout(Duration::from_secs(5), live.next()).await.expect("event shown").unwrap();
            took.push(t.elapsed());
        }
        took.sort();
        let (p50, p99) = (took[took.len() / 2], took[took.len() * 99 / 100]);
        eprintln!("push → shown over Redis: p50 {p50:?}, p99 {p99:?}, max {:?}", took[took.len() - 1]);
        assert!(p50 < Duration::from_millis(20), "showing an event takes {p50:?} (p50)");
        relay.abort();
    }
    /// The thread's streams of an instance relaying `c`'s notices (the cluster loop's part).
    fn relaying(runs: &Arc<crate::runs::RunManager>, c: &Arc<dyn Cluster>) -> tokio::task::JoinHandle<()> {
        let (runs, mut rx) = (runs.clone(), c.subscribe());
        tokio::spawn(async move {
            while let Ok(n) = rx.recv().await {
                runs.relay(&n).await;
            }
        })
    }

    /// A notice a writer's retried pipeline sends again (its first `PUBLISH` went through, the
    /// reply was lost) does not show its events twice: a non-resumable run's events are only in
    /// their notice. Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test notice_sent_again`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_notice_sent_again_shows_once() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/again").await.unwrap());
        let runs = Arc::new(crate::runs::RunManager::new(Some(c.clone()), Duration::from_secs(120)));
        subscribed(&*c).await;
        let relay = relaying(&runs, &c);
        let (run, thread) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        let mut hub = runs.subscribe_thread(&thread).await;
        // the notice as the writer published it
        let mut raw = redis::Client::open(redis.uri()).unwrap().get_async_pubsub().await.unwrap();
        raw.psubscribe("*").await.unwrap();
        let h = runs.new_handle(&run, &thread, false);
        h.push("values".into(), json!({"i": 0}));
        let (channel, payload) = {
            let mut msgs = raw.on_message();
            let m = tokio::time::timeout(Duration::from_secs(5), msgs.next()).await.expect("the notice").unwrap();
            (m.get_channel_name().to_string(), m.get_payload::<String>().unwrap())
        };
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), hub.recv()).await.expect("shown").unwrap().ev.data, json!({"i": 0}));
        let mut conn = redis::Client::open(redis.uri()).unwrap().get_multiplexed_async_connection().await.unwrap();
        let _: () = conn.publish(&channel, &payload).await.unwrap();
        h.push("values".into(), json!({"i": 1}));
        let mut shown = Vec::new();
        while let Ok(Ok(e)) = tokio::time::timeout(Duration::from_secs(2), hub.recv()).await {
            shown.push(e.ev.data["i"].clone());
        }
        assert_eq!(shown, [json!(1)], "after the notice sent again");
        relay.abort();
    }

    /// Notices published while an instance's subscription reconnects (a Redis restart) are
    /// missed; its thread streams still show what was logged meanwhile once it is back, not only
    /// after the thread's next write. Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test
    /// logged_while_resubscribing`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_logged_while_resubscribing_are_shown() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/resync").await.unwrap());
        let runs = Arc::new(crate::runs::RunManager::new(Some(c.clone()), Duration::from_secs(120)));
        subscribed(&*c).await;
        let relay = relaying(&runs, &c);
        let mut missed = Vec::new();
        for round in 0..3 {
            let thread = uuid::Uuid::new_v4().to_string();
            let h = runs.new_handle(&uuid::Uuid::new_v4().to_string(), &thread, true);
            let mut hub = runs.subscribe_thread(&thread).await;
            runs.publish_thread(&thread, "state_update", json!({"i": 0}), true);
            tokio::time::timeout(Duration::from_secs(5), hub.recv()).await.expect("shown before the restart").unwrap();
            redis.docker(&["restart", "-t", "0"]);
            h.push("values".into(), json!({"i": 1}));
            runs.publish_thread(&thread, "state_update", json!({"i": 2}), true);
            let mut shown = Vec::new();
            while shown.len() < 2 {
                match tokio::time::timeout(Duration::from_secs(10), hub.recv()).await {
                    Ok(Ok(e)) => shown.push(e.ev.data["i"].clone()),
                    _ => break,
                }
            }
            if shown != [json!(1), json!(2)] {
                missed.push((round, shown));
            }
        }
        assert!(missed.is_empty(), "rounds whose events logged during the restart were not shown: {missed:?}");
        relay.abort();
    }
    /// Thread-only events (state updates) of two threads written in one batch reach both
    /// threads' streams. Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test two_threads_in_one_batch`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_threads_in_one_batch_are_both_shown() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let c: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/two-threads").await.unwrap());
        let runs = Arc::new(crate::runs::RunManager::new(Some(c.clone()), Duration::from_secs(120)));
        subscribed(&*c).await;
        let relay = relaying(&runs, &c);
        let threads: Vec<String> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        let mut hubs = Vec::new();
        for t in &threads[1..] {
            hubs.push(runs.subscribe_thread(t).await);
        }
        // the writer holds the first event while Redis is frozen; the next two queue behind it and
        // go in one batch
        redis.docker(&["pause"]);
        runs.publish_thread(&threads[0], "state_update", json!({"t": 0}), true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        runs.publish_thread(&threads[1], "state_update", json!({"t": 1}), true);
        runs.publish_thread(&threads[2], "state_update", json!({"t": 2}), true);
        redis.docker(&["unpause"]);
        for (i, hub) in hubs.iter_mut().enumerate() {
            let shown = tokio::time::timeout(Duration::from_secs(5), hub.recv()).await.map(|e| e.unwrap().ev.data.clone());
            assert_eq!(shown.ok(), Some(json!({"t": i + 1})), "thread {} of the batch", i + 1);
        }
        relay.abort();
    }

    /// A non-resumable run's `run_done` is only published (no thread key, as upstream keeps no
    /// thread stream after non-resumable runs) and still shows in its place among the thread's
    /// logged events and its runs' events on another instance: queued together (a run's logged
    /// events before and after it), and when that instance reads the thread's log only after the
    /// next batch was appended.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test thread_events_keep`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thread_events_keep_their_order() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/order").await.unwrap());
        let redis_api = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/order").await.unwrap());
        let api: Arc<dyn Cluster> = redis_api.clone();
        let (writer, reader) = (crate::runs::RunManager::new(Some(worker.clone()), Duration::from_secs(120)), Arc::new(crate::runs::RunManager::new(Some(api.clone()), Duration::from_secs(120))));
        subscribed(&*api).await;
        let stored = |thread: &str| {
            let (mut conn, key) = (redis_api.conn.clone(), redis_api.keys.thread(thread));
            async move { conn.exists::<_, bool>(key).await.unwrap() }
        };
        let done = |i: usize| json!({"i": i, "status": "run_done", "run_id": uuid::Uuid::new_v4().to_string()});

        let quiet = uuid::Uuid::new_v4().to_string();
        writer.publish_thread(&quiet, "metadata", done(0), false);
        worker.flush().await;
        assert!(!stored(&quiet).await, "a thread key for a non-resumable run's end");

        let relay = relaying(&reader, &api);
        let thread = uuid::Uuid::new_v4().to_string();
        let mut hub = reader.subscribe_thread(&thread).await;
        let h = writer.new_handle(&uuid::Uuid::new_v4().to_string(), &thread, true);
        redis.docker(&["pause"]);
        writer.publish_thread(&uuid::Uuid::new_v4().to_string(), "state_update", json!({}), true);
        tokio::time::sleep(Duration::from_millis(200)).await;
        writer.publish_thread(&thread, "state_update", json!({"i": 0}), true);
        h.push("values".into(), json!({"i": 1}));
        writer.publish_thread(&thread, "metadata", done(2), false);
        h.push("values".into(), json!({"i": 3}));
        writer.publish_thread(&thread, "state_update", json!({"i": 4}), true);
        redis.docker(&["unpause"]);
        let mut shown = Vec::new();
        while let Ok(Ok(e)) = tokio::time::timeout(Duration::from_secs(3), hub.recv()).await {
            shown.push(e.ev.data["i"].as_u64().unwrap());
        }
        assert_eq!(shown, [0, 1, 2, 3, 4], "queued together");

        let thread = uuid::Uuid::new_v4().to_string();
        let mut hub = reader.subscribe_thread(&thread).await;
        relay.abort();
        let _ = relay.await;
        let mut rx = api.subscribe();
        writer.publish_thread(&thread, "state_update", json!({"i": 0}), true);
        writer.publish_thread(&thread, "metadata", done(1), false);
        worker.flush().await;
        writer.publish_thread(&thread, "state_update", json!({"i": 2}), true);
        worker.flush().await;
        while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            reader.relay(&n).await;
        }
        let mut shown = Vec::new();
        while let Ok(e) = hub.try_recv() {
            shown.push(e.ev.data["i"].as_u64().unwrap());
        }
        assert_eq!(shown, [0, 1, 2], "two batches");
    }

    /// A thread stream starts after the notices sent before it, also those this instance has not
    /// relayed yet: a non-resumable run's `run_done`, flushed before its `/wait` returned, does
    /// not show on a stream joined after that (upstream's thread stream subscribes to the
    /// thread's channel then).
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test a_stream_starts_after`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stream_starts_after_the_notices_sent_before_it() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/start").await.unwrap());
        let api: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/start").await.unwrap());
        let (writer, reader) = (crate::runs::RunManager::new(Some(worker.clone()), Duration::from_secs(120)), Arc::new(crate::runs::RunManager::new(Some(api.clone()), Duration::from_secs(120))));
        subscribed(&*api).await;
        let thread = uuid::Uuid::new_v4().to_string();
        let mut rx = api.subscribe();
        writer.publish_thread(&thread, "metadata", json!({"i": 0, "status": "run_done", "run_id": uuid::Uuid::new_v4().to_string()}), false);
        worker.flush().await;
        let mut held = vec![rx.recv().await.unwrap()];
        let mut started = tokio::spawn({
            let reader = reader.clone();
            let thread = thread.clone();
            async move { reader.subscribe_thread(&thread).await }
        });
        let mut hub = loop {
            tokio::select! {
                hub = &mut started => break hub.unwrap(),
                n = rx.recv() => {
                    held.push(n.unwrap());
                    if held.last().unwrap().channel == "lgs_marked" {
                        for n in held.drain(..) {
                            reader.relay(&n).await;
                        }
                    }
                }
            }
        };
        for n in held.drain(..) {
            reader.relay(&n).await;
        }
        writer.publish_thread(&thread, "state_update", json!({"i": 1}), true);
        worker.flush().await;
        while let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            reader.relay(&n).await;
        }
        let mut shown = Vec::new();
        while let Ok(e) = hub.try_recv() {
            shown.push(e.ev.data["i"].as_u64().unwrap());
        }
        assert_eq!(shown, [1], "only what was sent after the stream started");
    }

    /// A stream whose mark is not answered (this instance's subscription is being made again,
    /// as after a Redis restart) starts at the mark's head: what the log took after the mark
    /// shows, nothing is lost while the stream waits.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test an_unanswered_mark`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unanswered_mark_starts_the_stream_at_its_head() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/unanswered").await.unwrap());
        let api: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/unanswered").await.unwrap());
        let (writer, reader) = (crate::runs::RunManager::new(Some(worker.clone()), Duration::from_secs(120)), Arc::new(crate::runs::RunManager::new(Some(api.clone()), Duration::from_secs(120))));
        subscribed(&*api).await;
        let relay = relaying(&reader, &api);
        let client = redis::Client::open(redis.uri()).unwrap();
        let mut raw = client.get_multiplexed_async_connection().await.unwrap();
        let _: i64 = redis::cmd("CLIENT").arg("KILL").arg("TYPE").arg("pubsub").query_async(&mut raw).await.unwrap();
        let mut watch = client.get_async_pubsub().await.unwrap();
        watch.psubscribe("*marked:*").await.unwrap();
        let thread = uuid::Uuid::new_v4().to_string();
        let started = tokio::spawn({
            let reader = reader.clone();
            let thread = thread.clone();
            async move { reader.subscribe_thread(&thread).await }
        });
        watch.on_message().next().await.expect("the stream's mark");
        writer.publish_thread(&thread, "state_update", json!({"i": 1}), true);
        worker.flush().await;
        let mut hub = started.await.unwrap();
        writer.publish_thread(&thread, "state_update", json!({"i": 2}), true);
        worker.flush().await;
        let mut shown = Vec::new();
        while shown.len() < 2
            && let Ok(Ok(e)) = tokio::time::timeout(Duration::from_secs(10), hub.recv()).await
        {
            shown.push(e.ev.data["i"].as_u64().unwrap());
        }
        relay.abort();
        assert_eq!(shown, [1, 2], "what was sent after the mark");
    }

    /// After a lag (notices dropped on this instance), the catch-up read stops where the log was
    /// once the notices still queued are relayed: a non-resumable run's `run_done` still queued
    /// shows before the next `state_update`, not after it.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test a_lag_keeps`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lag_keeps_the_thread_order() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let worker: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/lag").await.unwrap());
        let api: Arc<dyn Cluster> = Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/lag").await.unwrap());
        let (writer, reader) = (crate::runs::RunManager::new(Some(worker.clone()), Duration::from_secs(120)), Arc::new(crate::runs::RunManager::new(Some(api.clone()), Duration::from_secs(120))));
        subscribed(&*api).await;
        let thread = uuid::Uuid::new_v4().to_string();
        let relay = relaying(&reader, &api);
        let mut hub = reader.subscribe_thread(&thread).await;
        relay.abort();
        let _ = relay.await;
        let mut rx = api.subscribe();
        writer.publish_thread(&thread, "state_update", json!({"i": 0}), true);
        worker.flush().await;
        for _ in 0..8300 {
            worker.append("", &uuid::Uuid::new_v4().to_string(), ev(0), true, None);
        }
        worker.flush().await;
        writer.publish_thread(&thread, "metadata", json!({"i": 1, "status": "run_done", "run_id": uuid::Uuid::new_v4().to_string()}), false);
        writer.publish_thread(&thread, "state_update", json!({"i": 2}), true);
        worker.flush().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut lagged = 0;
        loop {
            match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(n)) => {
                    reader.relay(&n).await;
                }
                Ok(Err(broadcast::error::RecvError::Lagged(k))) => {
                    lagged += k;
                    reader.catch_up().await;
                }
                _ => break,
            }
        }
        let mut shown = Vec::new();
        while let Ok(e) = hub.try_recv() {
            shown.push(e.ev.data["i"].as_u64().unwrap());
        }
        assert!(lagged > 0, "no lag");
        assert_eq!(shown, [0, 1, 2]);
    }

    /// Two instances writing one thread at once: one's `run_done` (published only) shows before
    /// that instance's next `state_update` whatever order the other's notice comes in.
    /// Needs docker: `LGS_TEST_REDIS_IMAGE=redis:6 cargo test two_writers`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_writers_keep_each_ones_order() {
        let Ok(image) = std::env::var("LGS_TEST_REDIS_IMAGE") else {
            eprintln!("skipped: set LGS_TEST_REDIS_IMAGE (e.g. redis:6) to run against a disposable Redis container");
            return;
        };
        let redis = Container::start(&image);
        redis.ready().await;
        let connect = || async { Arc::new(RedisCluster::connect(&redis.uri(), "postgres://test/two-writers").await.unwrap()) as Arc<dyn Cluster> };
        let (ca, cb, api) = (connect().await, connect().await, connect().await);
        let (wa, wb) = (crate::runs::RunManager::new(Some(ca.clone()), Duration::from_secs(120)), crate::runs::RunManager::new(Some(cb.clone()), Duration::from_secs(120)));
        let reader = Arc::new(crate::runs::RunManager::new(Some(api.clone()), Duration::from_secs(120)));
        subscribed(&*api).await;
        let relay = relaying(&reader, &api);
        let mut wrong = Vec::new();
        for round in 0..30usize {
            let thread = uuid::Uuid::new_v4().to_string();
            let mut hub = reader.subscribe_thread(&thread).await;
            redis.docker(&["pause"]);
            wa.publish_thread(&uuid::Uuid::new_v4().to_string(), "state_update", json!({}), true);
            wb.publish_thread(&uuid::Uuid::new_v4().to_string(), "state_update", json!({}), true);
            tokio::time::sleep(Duration::from_millis(200)).await;
            for _ in 0..(round % 4) * 500 {
                ca.append("", &uuid::Uuid::new_v4().to_string(), ev(0), true, None);
            }
            wa.publish_thread(&thread, "state_update", json!({"w": "a"}), true);
            wb.publish_thread(&thread, "metadata", json!({"w": "done", "status": "run_done", "run_id": uuid::Uuid::new_v4().to_string()}), false);
            wb.publish_thread(&thread, "state_update", json!({"w": "b"}), true);
            redis.docker(&["unpause"]);
            let _ = tokio::join!(ca.flush(), cb.flush());
            let mut shown = Vec::new();
            while shown.len() < 3 {
                match tokio::time::timeout(Duration::from_millis(1500), hub.recv()).await {
                    Ok(Ok(e)) => shown.push(e.ev.data["w"].as_str().unwrap().to_string()),
                    _ => break,
                }
            }
            let at = |w: &str| shown.iter().position(|x| x == w);
            if shown.len() != 3 || at("done") > at("b") {
                wrong.push((round, shown));
            }
        }
        relay.abort();
        assert!(wrong.is_empty(), "rounds with b's run_done out of place: {wrong:?}");
    }
}
