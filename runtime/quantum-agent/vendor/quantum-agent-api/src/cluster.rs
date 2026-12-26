//! Several server instances on one Postgres database: a shared run event log, cross-instance
//! notifications (new events, run completion, cancellation) and run ownership leases.
//!
//! - Every run event is appended to `lgs_stream` (one writer task per instance, multi-row
//!   inserts, one `NOTIFY lgs_stream` per batch), with a global sequence, so an instance that does
//!   not execute a run can join its stream (from the current point, or after `Last-Event-ID` for
//!   resumable runs) and its `/threads/{id}/stream` subscribers see it. A finished run's output
//!   is in `lgs_stream_done` (`/join` from any instance).
//! - `NOTIFY lgs_cancel` carries cancellations to the instance executing the run;
//!   `NOTIFY lgs_run_done` wakes runs queued behind a finished one on another instance.
//! - Runs are owned through a lease (`lgs_run.owner`, `lease_until`) the owner renews; a run
//!   whose owner stopped renewing is taken over by another instance (a run cut off while
//!   executing is retried, as the reference's runtime retries runs left running).
//!
//! With `REDIS_URI` (the production stack, as upstream's `langgraph up`), the log and the
//! notifications go through Redis instead ([`RedisCluster`]); leases and claims stay in Postgres.
//!
//! The in-memory configuration has no [`Cluster`]: one process, its own log.

#[cfg(feature = "postgres")]
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
#[cfg(feature = "postgres")]
use serde_json::json;
use tokio::sync::broadcast;
#[cfg(feature = "postgres")]
use tokio::sync::mpsc;

use crate::runs::SseEvent;

/// Run events the shared log could not take (`lg_api_streaming_data_loss_counter`, upstream's
/// `streaming_data_loss_counter`): joins and resumes on other instances miss them.
pub static STREAMING_DATA_LOSS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A cross-instance notification.
#[derive(Clone, Debug)]
pub struct Notice {
    pub channel: String,
    pub payload: Value,
    /// A run's entries the notice carries (the Redis log's `lgs_stream` notices), so that a
    /// reader following the run takes them without reading the log ([`Cluster::take_carried`]).
    pub carried: Option<Arc<Carried>>,
}

/// The entries one log write appended for a run, as its notice carries them.
#[derive(Debug)]
pub struct Carried {
    /// The global sequence of the run's entry before them that the same writer appended (-1:
    /// none): a reader whose cursor is there has everything before them.
    pub prev: i64,
    /// Whether they are in the log too (a resumable run's). A non-resumable run's events are
    /// only published, as upstream's: its notices are the only place they are.
    pub logged: bool,
    /// The entries as logged, in order.
    pub raw: Vec<String>,
}

/// One logged event read back: its global sequence and the event.
pub type LoggedEvent = (i64, Arc<SseEvent>);

/// How far a reader has read a run's or a thread's log: the global sequence it read up to, and
/// where the backend found the last entry it looked at, so that a reader following a log reads
/// only what was appended since (not the whole log on every notice).
#[derive(Clone, Debug)]
pub struct Cursor {
    /// Events up to this global sequence are read.
    pub after: i64,
    /// The Redis log's list index of the last entry read, and that entry (checked before use:
    /// trims shift the list).
    #[cfg(feature = "postgres")]
    at: Option<(i64, String)>,
}

impl Cursor {
    /// Before the first event.
    pub fn start() -> Self {
        Self::after(-1)
    }

    /// After global sequence `seq`.
    pub fn after(seq: i64) -> Self {
        Cursor {
            after: seq,
            #[cfg(feature = "postgres")]
            at: None,
        }
    }
}

/// Called once an appended event is in the shared log, with the event as logged (`Some`, with the
/// id the log keeps it under: [`Cluster::append`]), or given up (`None`; also when dropped
/// unwritten). The instance executing a run shows an event to its own live run streams only from
/// here, so no client holds an event that no replay has. Upstream does the same: its clients
/// receive events from Redis (`Runs.Stream.join` yields the core's events with their Redis
/// Streams entry ids) after the worker's `Runs.Stream.publish` wrote them there.
pub struct Written(Option<Box<dyn FnOnce(Option<Arc<SseEvent>>) + Send + Sync>>);

impl Written {
    pub fn new(f: impl FnOnce(Option<Arc<SseEvent>>) + Send + Sync + 'static) -> Self {
        Written(Some(Box::new(f)))
    }

    pub fn done(mut self, logged: Option<Arc<SseEvent>>) {
        if let Some(f) = self.0.take() {
            f(logged);
        }
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(None);
        }
    }
}

/// The run lease (`QUANTUM_AGENT_RUN_LEASE_SECS`, at least 1 s; 60 s by default). A run whose
/// instance died is taken over once its lease ran out, as upstream's sweeper takes over runs past
/// their heartbeat window (`BG_JOB_HEARTBEAT`, 120 s, swept every 2 minutes); the takeover lands
/// within `RESUMABLE_STREAM_TTL_SECONDS` (120 s), while the run's earlier events are still in the
/// stream log.
pub fn lease_from_env() -> Duration {
    let secs = std::env::var("QUANTUM_AGENT_RUN_LEASE_SECS").ok().and_then(|s| s.parse::<f64>().ok()).unwrap_or(60.0);
    Duration::from_secs_f64(secs.max(1.0))
}

/// Shared state of several server instances.
#[async_trait]
pub trait Cluster: Send + Sync {
    /// This instance's id (run lease owner).
    fn instance_id(&self) -> &str;
    /// How long a run lease lasts without renewal.
    fn lease(&self) -> Duration;
    /// Append an event of `run_id` (empty for thread-only events) on `thread_id` (queued, in
    /// order); `written` is called once it is written (or given up), in append order. `replay`:
    /// kept for replays (a resumable run's events, resumable thread-only events); otherwise the Redis log
    /// only publishes it to the instances following the run, as upstream publishes a
    /// non-resumable run's events without storing them (the Postgres log keeps every event).
    /// The Redis log gives a kept event its id, one authority for every instance's events in
    /// log order, as upstream's `XADD … *`; the Postgres log keeps the instance's.
    fn append(&self, run_id: &str, thread_id: &str, ev: Arc<SseEvent>, replay: bool, written: Option<Written>);
    /// A run finished with `output` (after its queued events). The Postgres log keeps the
    /// output; the Redis log keeps none (as upstream's) and announces the end to the followers
    /// with the output, so a later join answers from the run's thread.
    fn finish(&self, run_id: &str, thread_id: &str, output: Value, resumable: bool);
    /// Wait until everything appended so far is written (or given up). A run's terminal
    /// status is recorded after this, so an instance that sees the run finished finds its
    /// events in the log, as upstream publishes each event before the worker sets the status.
    async fn flush(&self) {}
    /// Events of a run after `cursor`, which moves past them, and whether it finished (its
    /// output). `Err`: the log could not be read, `cursor` unchanged.
    async fn read_run(&self, run_id: &str, cursor: &mut Cursor) -> Result<(Vec<LoggedEvent>, Option<Value>), String>;
    /// The events a notice carried for a run, when they follow `cursor` (which moves past them)
    /// — what [`read_run`](Self::read_run) would return, without reading the log; `None` when
    /// they do not follow it (a notice missed, another writer) and the log must be read.
    fn take_carried(&self, _carried: &Carried, _cursor: &mut Cursor) -> Option<Vec<LoggedEvent>> {
        None
    }
    /// Whether a run's events are in the log ([`read_run`](Self::read_run) has them): every
    /// run's in the Postgres log; in the Redis log a resumable run's only (see `append`).
    fn logs(&self, resumable: bool) -> bool {
        let _ = resumable;
        true
    }
    /// Whether a run's notices announce its end (`done` once its output is logged) and
    /// `lgs_resync` follows every gap in them, so a follower waits for the end instead of
    /// checking the run's record while the run is quiet.
    fn announces_end(&self) -> bool {
        false
    }
    /// A finished run's output, without its events, where the log keeps it.
    async fn read_output(&self, run_id: &str) -> Option<Value> {
        self.read_run(run_id, &mut Cursor::after(i64::MAX)).await.ok()?.1
    }
    /// Events on a thread after `cursor` up to global sequence `upto` (every instance's, in log
    /// order), which moves past them. `Err`: the log could not be read, `cursor` unchanged.
    async fn read_thread(&self, thread_id: &str, cursor: &mut Cursor, upto: i64) -> Result<Vec<(String, LoggedEvent)>, String>;
    /// The logged events of a thread a client can resume after (`Last-Event-ID` on
    /// `/threads/{id}/stream`), every instance's, in log order.
    async fn thread_log(&self, thread_id: &str) -> Result<Vec<Arc<SseEvent>>, String>;
    /// The current end of the log.
    async fn head(&self) -> i64;
    /// Ask for `lgs_caught_up` with the log's head, sent after every notice sent so far: thread
    /// streams catch up with the log after a gap (`lgs_resync`, a lag) up to there, not past
    /// events whose notices are still queued. `false`: not sent (the Postgres log, whose
    /// notices carry no events; Redis unreachable), catch up with the whole log.
    async fn catch_up(&self) -> bool {
        false
    }
    /// Ask for `lgs_marked` with `token` and the log's head, sent after every notice sent so
    /// far: a thread stream starts where this instance's relay has shown those notices
    /// ([`RunManager::subscribe_thread`](crate::runs::RunManager::subscribe_thread)). The head
    /// sent; `None`: not sent (the Postgres log, whose notices carry no events; Redis
    /// unreachable).
    async fn mark(&self, token: u64) -> Option<i64> {
        let _ = token;
        None
    }
    /// Notifications (`lgs_stream`, `lgs_cancel`, `lgs_run_done`; `lgs_resync` when they may have
    /// been missed: the subscription was made again).
    fn subscribe(&self) -> broadcast::Receiver<Notice>;
    /// Ask the instance executing `run_id` to cancel it.
    async fn cancel(&self, run_id: &str, action: &str, reason: &str);
    /// A run on `thread_id` finished (queued runs on other instances may start).
    async fn run_done(&self, thread_id: &str);
    /// An API-only instance (`N_JOBS_PER_WORKER=0`) queued a run on `thread_id`: the workers
    /// claim it at once (`lgs_run_done` with `queued: true`), as upstream's queue workers.
    async fn run_queued(&self, thread_id: &str);
    /// Forget logs of runs finished before the retention periods.
    async fn sweep(&self, stream_retention: Duration, resumable_retention: Duration);
    /// The backend carrying the log answers (`/ok?check_db=1`): its name and the result.
    async fn ping(&self) -> (&'static str, Result<(), String>);
}

#[cfg(feature = "postgres")]
pub use pg::PgCluster;

#[cfg(feature = "postgres")]
#[path = "cluster_redis.rs"]
mod redis_impl;
#[cfg(feature = "postgres")]
pub use redis_impl::{RedisCluster, redis_uri};

#[cfg(feature = "postgres")]
mod pg {
    use super::*;
    use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
    use futures::StreamExt;
    use tokio_postgres::AsyncMessage;
    #[cfg(feature = "tls")]
    use crate::tls::connect_tls_one;
    #[cfg(feature = "tls")]
    use quantum_agent_checkpoint_postgres::tls::PgTls;
    #[cfg(not(feature = "tls"))]
    use tokio_postgres::NoTls;

    const MIGRATIONS: &str = "
        CREATE TABLE IF NOT EXISTS lgs_stream (
            seq BIGSERIAL PRIMARY KEY, run_id TEXT NOT NULL, thread_id TEXT NOT NULL, instance TEXT NOT NULL,
            id TEXT NOT NULL, event TEXT NOT NULL, data JSON NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now());
        CREATE INDEX IF NOT EXISTS lgs_stream_run_idx ON lgs_stream (run_id, seq);
        CREATE INDEX IF NOT EXISTS lgs_stream_thread_idx ON lgs_stream (thread_id, seq);
        CREATE TABLE IF NOT EXISTS lgs_stream_done (
            run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, output JSON, resumable BOOLEAN NOT NULL DEFAULT false,
            done_at TIMESTAMPTZ NOT NULL DEFAULT now());
        -- `json` keeps key order (events and outputs are relayed as written); earlier tables had JSONB
        DO $$ BEGIN
            IF (SELECT data_type FROM information_schema.columns WHERE table_name = 'lgs_stream' AND column_name = 'data') = 'jsonb' THEN
                ALTER TABLE lgs_stream ALTER COLUMN data TYPE JSON USING data::json;
            END IF;
            IF (SELECT data_type FROM information_schema.columns WHERE table_name = 'lgs_stream_done' AND column_name = 'output') = 'jsonb' THEN
                ALTER TABLE lgs_stream_done ALTER COLUMN output TYPE JSON USING output::json;
            END IF;
        END $$;
    ";

    enum Write {
        Event { run_id: String, thread_id: String, ev: Arc<SseEvent>, written: Option<Written> },
        Done { run_id: String, thread_id: String, output: Value, resumable: bool },
        /// Acknowledged once the writes queued before it are written.
        Flush(tokio::sync::oneshot::Sender<()>),
    }

    /// [`Cluster`] on Postgres (`LISTEN`/`NOTIFY` and the `lgs_stream*` tables).
    pub struct PgCluster {
        id: String,
        pool: Pool,
        tx: mpsc::UnboundedSender<Write>,
        notices: broadcast::Sender<Notice>,
        lease: Duration,
    }

    impl PgCluster {
        pub async fn connect(uri: &str) -> Result<Self, String> {
            let pg: tokio_postgres::Config = uri.parse().map_err(|e| format!("database uri: {e}"))?;
            let mgr = {
                #[cfg(feature = "tls")]
                {
                    Manager::from_config(pg, PgTls::new(), ManagerConfig { recycling_method: RecyclingMethod::Fast })
                }
                #[cfg(not(feature = "tls"))]
                {
                    Manager::from_config(pg, NoTls, ManagerConfig { recycling_method: RecyclingMethod::Fast })
                }
            };
            let pool = Pool::builder(mgr)
                .max_size(4)
                .runtime(deadpool_postgres::Runtime::Tokio1)
                .wait_timeout(Some(Duration::from_secs(30)))
                .create_timeout(Some(Duration::from_secs(5)))
                .recycle_timeout(Some(Duration::from_secs(5)))
                .build()
                .map_err(|e| format!("pool: {e}"))?;
            let c = pool.get().await.map_err(|e| format!("connect: {e}"))?;
            crate::pg::with_migration_lock(&c, async { c.batch_execute(MIGRATIONS).await.map_err(|e| format!("stream log migrations: {}", crate::pg::pg_error(&e))) }).await?;
            let (notices, _) = broadcast::channel(8192);
            tokio::spawn(listen(uri.to_string(), notices.clone()));
            let (tx, rx) = mpsc::unbounded_channel();
            let id = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
            tokio::spawn(writer(pool.clone(), rx, id.clone()));
            Ok(PgCluster { id, pool, tx, notices, lease: lease_from_env() })
        }
    }

    /// Keep a `LISTEN` connection, reconnecting after failures.
    async fn listen(uri: String, out: broadcast::Sender<Notice>) {
        loop {
            let dial = {
                #[cfg(feature = "tls")]
                {
                    connect_tls_one(&uri).await
                }
                #[cfg(not(feature = "tls"))]
                {
                    tokio_postgres::connect(&uri, NoTls)
                        .await
                        .map(|(c, conn)| (c, crate::pg::PgConn::Raw(conn)))
                        .map_err(|e| format!("connect: {e}"))
                }
            };
            match dial {
                Ok((client, mut conn)) => {
                    let (ntx, mut nrx) = mpsc::unbounded_channel::<Notice>();
                    let driver = tokio::spawn(async move {
                        let mut stream = futures::stream::poll_fn(move |cx| conn.poll_message(cx));
                        while let Some(m) = stream.next().await {
                            match m {
                                Ok(AsyncMessage::Notification(n)) => {
                                    let payload = serde_json::from_str(n.payload()).unwrap_or(Value::String(n.payload().into()));
                                    let _ = ntx.send(Notice { channel: n.channel().to_string(), payload, carried: None });
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    tracing::warn!(error = %e, "LISTEN connection failed");
                                    break;
                                }
                            }
                        }
                    });
                    if let Err(e) = client.batch_execute("LISTEN lgs_stream; LISTEN lgs_cancel; LISTEN lgs_run_done").await {
                        tracing::warn!(error = %e, "LISTEN failed");
                    } else {
                        let _ = out.send(Notice { channel: "lgs_resync".into(), payload: Value::Null, carried: None });
                        while let Some(n) = nrx.recv().await {
                            let _ = out.send(n);
                        }
                    }
                    driver.abort();
                }
                Err(e) => tracing::warn!(error = %e, "LISTEN connect failed"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// How long a batch is retried while the database is unreachable (a restart) before its
    /// events are given up.
    const WRITE_RETRY: Duration = Duration::from_secs(60);

    /// Batch queued writes into multi-row inserts, then notify once per batch. A batch is
    /// retried while the database is unreachable, for up to [`WRITE_RETRY`].
    async fn writer(pool: Pool, mut rx: mpsc::UnboundedReceiver<Write>, instance: String) {
        while let Some(first) = rx.recv().await {
            let mut queued = vec![first];
            while queued.len() < 500 {
                match rx.try_recv() {
                    Ok(w) => queued.push(w),
                    Err(_) => break,
                }
            }
            let (batch, flushes) = split_flushes(queued);
            if batch.is_empty() {
                for ack in flushes {
                    let _ = ack.send(());
                }
                continue;
            }
            let deadline = tokio::time::Instant::now() + WRITE_RETRY;
            let mut delay = Duration::from_millis(50);
            let mut ok = true;
            while let Err(e) = write_batch(&pool, &batch, &instance).await {
                if tokio::time::Instant::now() + delay >= deadline {
                    let n = batch.iter().filter(|w| matches!(w, Write::Event { .. })).count();
                    tracing::error!(error = %e, events = n, "stream log write failed; events dropped");
                    STREAMING_DATA_LOSS.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    ok = false;
                    break;
                }
                tracing::warn!(error = %e, "stream log write failed; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(2));
            }
            // the events' `written` (in order) before the flushes: given up ones are dropped
            // unwritten
            if ok {
                for w in batch {
                    if let Write::Event { written: Some(w), ev, .. } = w {
                        w.done(Some(ev));
                    }
                }
            } else {
                drop(batch);
            }
            for ack in flushes {
                let _ = ack.send(());
            }
        }
    }

    /// Writes, and the flushes to acknowledge once they are written.
    fn split_flushes(queued: Vec<Write>) -> (Vec<Write>, Vec<tokio::sync::oneshot::Sender<()>>) {
        let (mut batch, mut flushes) = (Vec::with_capacity(queued.len()), Vec::new());
        for w in queued {
            match w {
                Write::Flush(ack) => flushes.push(ack),
                w => batch.push(w),
            }
        }
        (batch, flushes)
    }

    /// One batch in one transaction (a failed attempt leaves nothing to write twice): events,
    /// finished runs, and one notification per run (sent at commit).
    async fn write_batch(pool: &Pool, batch: &[Write], instance: &str) -> Result<(), String> {
        let err = |e: tokio_postgres::Error| crate::pg::pg_error(&e);
        let mut c = pool.get().await.map_err(|e| e.to_string())?;
        let tx = c.transaction().await.map_err(err)?;
        let mut runs: HashMap<&str, &str> = HashMap::new();
        let (mut r, mut t, mut i, mut e, mut d) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for w in batch {
            match w {
                Write::Event { run_id, thread_id, ev, .. } => {
                    runs.insert(run_id, thread_id);
                    r.push(run_id.as_str());
                    t.push(thread_id.as_str());
                    i.push(ev.id.as_str());
                    e.push(ev.event.as_str());
                    d.push(&ev.data);
                }
                Write::Done { run_id, thread_id, .. } => {
                    runs.insert(run_id, thread_id);
                }
                Write::Flush(_) => {}
            }
        }
        if !r.is_empty() {
            tx.execute(
                "INSERT INTO lgs_stream (run_id, thread_id, instance, id, event, data)
                 SELECT r, t, $6, i, e, d FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::json[]) AS x(r, t, i, e, d)",
                &[&r, &t, &i, &e, &d, &instance],
            )
            .await
            .map_err(err)?;
        }
        for w in batch {
            if let Write::Done { run_id, thread_id, output, resumable } = w {
                tx.execute(
                    "INSERT INTO lgs_stream_done (run_id, thread_id, output, resumable) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (run_id) DO UPDATE SET output = EXCLUDED.output, done_at = now()",
                    &[run_id, thread_id, output, resumable],
                )
                .await
                .map_err(err)?;
            }
        }
        for (run, th) in runs {
            let payload = json!({"run_id": run, "thread_id": th, "instance": instance}).to_string();
            tx.execute("SELECT pg_notify('lgs_stream', $1)", &[&payload]).await.map_err(err)?;
        }
        tx.commit().await.map_err(err)
    }

    fn row_event(r: &tokio_postgres::Row) -> LoggedEvent {
        (r.get::<_, i64>("seq"), Arc::new(SseEvent { id: r.get("id"), event: r.get("event"), data: r.get("data"), resumable: true }))
    }

    #[async_trait]
    impl Cluster for PgCluster {
        fn instance_id(&self) -> &str {
            &self.id
        }

        fn lease(&self) -> Duration {
            self.lease
        }

        fn append(&self, run_id: &str, thread_id: &str, ev: Arc<SseEvent>, _replay: bool, written: Option<Written>) {
            let _ = self.tx.send(Write::Event { run_id: run_id.into(), thread_id: thread_id.into(), ev, written });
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
            let c = self.pool.get().await.map_err(|e| e.to_string())?;
            let done = c.query_opt("SELECT output FROM lgs_stream_done WHERE run_id = $1", &[&run_id]).await.map_err(|e| e.to_string())?.map(|r| r.get::<_, Option<Value>>(0).unwrap_or(Value::Null));
            let rows = c.query("SELECT seq, id, event, data FROM lgs_stream WHERE run_id = $1 AND seq > $2 ORDER BY seq", &[&run_id, &cursor.after]).await.map_err(|e| e.to_string())?;
            let evs: Vec<LoggedEvent> = rows.iter().map(row_event).collect();
            if let Some((seq, _)) = evs.last() {
                cursor.after = *seq;
            }
            Ok((evs, done))
        }

        async fn read_thread(&self, thread_id: &str, cursor: &mut Cursor, upto: i64) -> Result<Vec<(String, LoggedEvent)>, String> {
            let c = self.pool.get().await.map_err(|e| e.to_string())?;
            let rows = c
                .query("SELECT seq, run_id, id, event, data FROM lgs_stream WHERE thread_id = $1 AND seq > $2 AND seq <= $3 ORDER BY seq", &[&thread_id, &cursor.after, &upto])
                .await
                .map_err(|e| e.to_string())?;
            let evs: Vec<(String, LoggedEvent)> = rows.iter().map(|r| (r.get::<_, String>("run_id"), row_event(r))).collect();
            if let Some((_, (seq, _))) = evs.last() {
                cursor.after = *seq;
            }
            Ok(evs)
        }

        async fn thread_log(&self, thread_id: &str) -> Result<Vec<Arc<SseEvent>>, String> {
            let c = self.pool.get().await.map_err(|e| e.to_string())?;
            let max = crate::runs::REPLAY_MAX_EVENTS as i64;
            let rows = c
                .query("SELECT * FROM (SELECT seq, id, event, data FROM lgs_stream WHERE thread_id = $1 ORDER BY seq DESC LIMIT $2) t ORDER BY seq", &[&thread_id, &max])
                .await
                .map_err(|e| e.to_string())?;
            Ok(rows.iter().map(|r| row_event(r).1).collect())
        }

        async fn head(&self) -> i64 {
            let Ok(c) = self.pool.get().await else { return 0 };
            c.query_one("SELECT COALESCE(MAX(seq), 0) FROM lgs_stream", &[]).await.map(|r| r.get::<_, i64>(0)).unwrap_or(0)
        }

        fn subscribe(&self) -> broadcast::Receiver<Notice> {
            self.notices.subscribe()
        }

        async fn cancel(&self, run_id: &str, action: &str, reason: &str) {
            if let Ok(c) = self.pool.get().await {
                let payload = json!({"run_id": run_id, "action": action, "reason": reason}).to_string();
                let _ = c.execute("SELECT pg_notify('lgs_cancel', $1)", &[&payload]).await;
            }
        }

        async fn run_done(&self, thread_id: &str) {
            if let Ok(c) = self.pool.get().await {
                let payload = json!({"thread_id": thread_id}).to_string();
                let _ = c.execute("SELECT pg_notify('lgs_run_done', $1)", &[&payload]).await;
            }
        }

        async fn run_queued(&self, thread_id: &str) {
            if let Ok(c) = self.pool.get().await {
                let payload = json!({"thread_id": thread_id, "queued": true}).to_string();
                let _ = c.execute("SELECT pg_notify('lgs_run_done', $1)", &[&payload]).await;
            }
        }

        async fn ping(&self) -> (&'static str, Result<(), String>) {
            let r = match self.pool.get().await {
                Ok(c) => c.simple_query("SELECT 1").await.map(drop).map_err(|e| crate::pg::pg_error(&e)),
                Err(e) => Err(e.to_string()),
            };
            ("postgres_stream", r)
        }

        async fn sweep(&self, stream_retention: Duration, resumable_retention: Duration) {
            let Ok(c) = self.pool.get().await else { return };
            let (s, r) = (stream_retention.as_secs_f64(), resumable_retention.as_secs_f64());
            let res = c
                .batch_execute(&format!(
                    "WITH gone AS (DELETE FROM lgs_stream_done WHERE done_at < now() - make_interval(secs => CASE WHEN resumable THEN {r} ELSE {s} END) RETURNING run_id)
                     DELETE FROM lgs_stream WHERE run_id IN (SELECT run_id FROM gone);
                     DELETE FROM lgs_stream WHERE run_id = '' AND created_at < now() - make_interval(secs => {s});"
                ))
                .await;
            if let Err(e) = res {
                tracing::warn!(error = %e, "stream log sweep failed");
            }
        }
    }
}
