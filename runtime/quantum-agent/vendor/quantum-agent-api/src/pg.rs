//! Postgres persistence: [`PgMeta`] (assistants, assistant versions, threads, runs, crons) and
//! the checkpointer's migrations (upstream `PostgresSaver.MIGRATIONS`, so the tables are the
//! ones `langgraph-checkpoint-postgres` reads and writes).
//!
//! Records are JSONB documents (`data`) keyed by id, as upstream's Postgres runtime stores them,
//! with a sequence column for insertion order. Keys come back in JSONB order, and a run's input
//! reaches its graph in that order, as on upstream's runtime.

#[cfg(feature = "tls")]
use crate::tls::connect_tls_one;
use async_trait::async_trait;
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
#[cfg(not(feature = "tls"))]
use tokio_postgres::NoTls;
use tokio_postgres::Socket;

use crate::jsonfmt::dumps;
use crate::meta::{
    AssistantQuery, Claim, DbError, DbResult, During, MetaStore, Modify, ModifyIf, SetLatest,
    ThreadQuery, Visible,
};
use crate::model::{Assistant, AssistantVersion, Cron, Run, RunStatus, Thread};

macro_rules! thread_rec {
    () => {
        "COALESCE(doc, (CASE WHEN vals IS NULL THEN data ELSE data || jsonb_build_object('values', vals) END)::json)"
    };
}

/// The server's own schema, applied in order and recorded in `lgs_migrations`.
const META_MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS lgs_assistant (
        assistant_id TEXT PRIMARY KEY, seq BIGSERIAL, data JSONB NOT NULL)",
    "CREATE TABLE IF NOT EXISTS lgs_assistant_version (
        assistant_id TEXT NOT NULL REFERENCES lgs_assistant (assistant_id) ON DELETE CASCADE,
        version INTEGER NOT NULL, data JSONB NOT NULL, PRIMARY KEY (assistant_id, version))",
    "CREATE TABLE IF NOT EXISTS lgs_thread (thread_id TEXT PRIMARY KEY, seq BIGSERIAL, data JSONB NOT NULL)",
    "CREATE TABLE IF NOT EXISTS lgs_run (
        run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, status TEXT NOT NULL, seq BIGSERIAL, data JSONB NOT NULL)",
    "CREATE INDEX IF NOT EXISTS lgs_run_thread_idx ON lgs_run (thread_id, seq)",
    "CREATE INDEX IF NOT EXISTS lgs_run_active_idx ON lgs_run (status) WHERE status IN ('pending', 'running')",
    "CREATE TABLE IF NOT EXISTS lgs_cron (cron_id TEXT PRIMARY KEY, seq BIGSERIAL, data JSONB NOT NULL)",
    // run ownership across instances (lease renewed by the executing instance)
    "ALTER TABLE lgs_run ADD COLUMN IF NOT EXISTS owner TEXT, ADD COLUMN IF NOT EXISTS lease_until TIMESTAMPTZ",
    // searches pushed down to SQL
    "CREATE INDEX IF NOT EXISTS lgs_thread_metadata_idx ON lgs_thread USING gin ((data->'metadata') jsonb_path_ops)",
    "CREATE INDEX IF NOT EXISTS lgs_assistant_metadata_idx ON lgs_assistant USING gin ((data->'metadata') jsonb_path_ops)",
    "CREATE INDEX IF NOT EXISTS lgs_thread_status_idx ON lgs_thread ((data->>'status'))",
    // `doc` is JSON, not JSONB, to keep a record's key order (JSONB orders keys by length)
    "ALTER TABLE lgs_assistant ADD COLUMN IF NOT EXISTS doc JSON",
    "ALTER TABLE lgs_assistant_version ADD COLUMN IF NOT EXISTS doc JSON",
    "ALTER TABLE lgs_thread ADD COLUMN IF NOT EXISTS doc JSON",
    "ALTER TABLE lgs_run ADD COLUMN IF NOT EXISTS doc JSON",
    "ALTER TABLE lgs_cron ADD COLUMN IF NOT EXISTS doc JSON",
    // a thread's values are only in `doc` now, so a values filter reads `doc` (this index);
    // rows written before `doc` existed get it from `data`
    "UPDATE lgs_thread SET doc = data::json WHERE doc IS NULL",
    "CREATE INDEX IF NOT EXISTS lgs_thread_values_idx ON lgs_thread USING gin (((doc->'values')::jsonb) jsonb_path_ops)",
    // `jsonb` rejects \u0000; replaced as `dumps` does
    "UPDATE lgs_assistant SET data = replace(doc::text, '\\u0000', '\\ufffd')::jsonb, doc = NULL WHERE doc IS NOT NULL",
    "UPDATE lgs_assistant_version SET data = replace(doc::text, '\\u0000', '\\ufffd')::jsonb, doc = NULL WHERE doc IS NOT NULL",
    "ALTER TABLE lgs_thread ADD COLUMN IF NOT EXISTS vals JSONB",
    "UPDATE lgs_thread SET data = replace(doc::text, '\\u0000', '\\ufffd')::jsonb - 'values', vals = replace(doc::text, '\\u0000', '\\ufffd')::jsonb -> 'values', doc = NULL WHERE doc IS NOT NULL",
    "UPDATE lgs_run SET data = replace(doc::text, '\\u0000', '\\ufffd')::jsonb, doc = NULL WHERE doc IS NOT NULL",
    "UPDATE lgs_cron SET data = replace(doc::text, '\\u0000', '\\ufffd')::jsonb, doc = NULL WHERE doc IS NOT NULL",
    "DROP INDEX IF EXISTS lgs_thread_values_idx",
    "UPDATE lgs_thread SET vals = data->'values', data = data - 'values' WHERE doc IS NULL AND data ? 'values'",
    "CREATE INDEX IF NOT EXISTS lgs_thread_vals_idx ON lgs_thread USING gin (vals jsonb_path_ops)",
    "CREATE INDEX IF NOT EXISTS lgs_thread_values_doc_idx ON lgs_thread USING gin (((doc->'values')::jsonb) jsonb_path_ops) WHERE doc IS NOT NULL",
    // upstream's `thread_status_idx (status, created_at DESC)`: a status search in its Postgres
    // runtime's default order reads its page in order
    "DROP INDEX IF EXISTS lgs_thread_status_idx",
    "CREATE INDEX IF NOT EXISTS lgs_thread_status_created_idx ON lgs_thread ((data->>'status'), (data->>'created_at') COLLATE \"C\" DESC)",
    // Postgres uses a partial index only for a filter arm that implies its predicate: the values
    // filter's `doc IS NULL` arm does, so each match is checked once
    "DROP INDEX IF EXISTS lgs_thread_vals_idx",
    "CREATE INDEX IF NOT EXISTS lgs_thread_vals_live_idx ON lgs_thread USING gin (vals jsonb_path_ops) WHERE doc IS NULL",
    // the body as TEXT, not JSONB (which reorders keys): sent as it was built
    "CREATE TABLE IF NOT EXISTS lgs_webhook (run_id TEXT PRIMARY KEY, body TEXT NOT NULL, owner TEXT NOT NULL, lease_until TIMESTAMPTZ NOT NULL)",
    "CREATE INDEX IF NOT EXISTS lgs_webhook_lease_idx ON lgs_webhook (lease_until)",
    // upstream's `thread_created_at_idx (created_at DESC)`: a search without a status filter, in
    // the default order, reads its page in order instead of sorting every thread
    "CREATE INDEX IF NOT EXISTS lgs_thread_created_idx ON lgs_thread ((data->>'created_at') COLLATE \"C\" DESC)",
    // move kwargs.checkpoint_id into kwargs.config.configurable, where upstream keeps it
    "UPDATE lgs_run SET data = jsonb_set(data #- '{kwargs,checkpoint_id}', '{kwargs,config,configurable,checkpoint_id}', data #> '{kwargs,checkpoint_id}')
        WHERE data #> '{kwargs,checkpoint_id}' IS NOT NULL AND jsonb_typeof(data #> '{kwargs,config,configurable}') = 'object'",
];

/// SQL for a custom-auth filter over `<col>` (a record's metadata), appending parameters
/// (`_check_filter_match` semantics: equality needs the key, `$contains` a list).
fn auth_sql(col: &str, f: &serde_json::Map<String, Value>, params: &mut Vec<Value>) -> String {
    let mut parts = Vec::new();
    for (k, v) in f {
        match k.as_str() {
            "$or" | "$and" => {
                let joiner = if k == "$or" { " OR " } else { " AND " };
                let groups: Vec<String> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .map(|g| format!("({})", auth_sql(col, g, params)))
                    .collect();
                if !groups.is_empty() {
                    parts.push(format!("({})", groups.join(joiner)));
                }
            }
            _ => {
                params.push(Value::String(k.clone()));
                let key = params.len();
                match v {
                    Value::Object(o) if !o.is_empty() => {
                        let (op, fv) = o.iter().next().expect("non-empty");
                        match op.as_str() {
                            "$eq" => {
                                params.push(fv.clone());
                                parts.push(format!(
                                    "COALESCE({col} -> ${key}::text = ${}::jsonb, false)",
                                    params.len()
                                ));
                            }
                            "$contains" => {
                                let arr = match fv {
                                    Value::Array(_) => fv.clone(),
                                    x => Value::Array(vec![x.clone()]),
                                };
                                params.push(arr);
                                parts.push(format!("COALESCE(jsonb_typeof({col} -> ${key}::text) = 'array' AND {col} -> ${key}::text @> ${}::jsonb, false)", params.len()));
                            }
                            _ => {}
                        }
                    }
                    v => {
                        params.push(v.clone());
                        parts.push(format!(
                            "COALESCE({col} -> ${key}::text = ${}::jsonb, false)",
                            params.len()
                        ));
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        "true".into()
    } else {
        parts.join(" AND ")
    }
}

const THREAD_ID_INDEX_LEFT_OUT: &str = "SELECT 1;";
const THREAD_ID_INDEXES: [&str; 3] = [
    "checkpoints_thread_id_idx",
    "checkpoint_blobs_thread_id_idx",
    "checkpoint_writes_thread_id_idx",
];

/// `PostgresSaver.MIGRATIONS` (langgraph-checkpoint-postgres), versioned in
/// `checkpoint_migrations` as upstream does, so an upstream saver sees an up-to-date schema.
const CHECKPOINT_MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS checkpoint_migrations (v INTEGER PRIMARY KEY);",
    "CREATE TABLE IF NOT EXISTS checkpoints (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL DEFAULT '',
    checkpoint_id TEXT NOT NULL,
    parent_checkpoint_id TEXT,
    type TEXT,
    checkpoint JSONB NOT NULL,
    metadata JSONB NOT NULL DEFAULT '{}',
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)
);",
    "CREATE TABLE IF NOT EXISTS checkpoint_blobs (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL DEFAULT '',
    channel TEXT NOT NULL,
    version TEXT NOT NULL,
    type TEXT NOT NULL,
    blob BYTEA,
    PRIMARY KEY (thread_id, checkpoint_ns, channel, version)
);",
    "CREATE TABLE IF NOT EXISTS checkpoint_writes (
    thread_id TEXT NOT NULL,
    checkpoint_ns TEXT NOT NULL DEFAULT '',
    checkpoint_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    idx INTEGER NOT NULL,
    channel TEXT NOT NULL,
    type TEXT,
    blob BYTEA NOT NULL,
    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)
);",
    "ALTER TABLE checkpoint_blobs ALTER COLUMN blob DROP not null;",
    "SELECT 1;",
    THREAD_ID_INDEX_LEFT_OUT,
    THREAD_ID_INDEX_LEFT_OUT,
    THREAD_ID_INDEX_LEFT_OUT,
    "ALTER TABLE checkpoint_writes ADD COLUMN IF NOT EXISTS task_path TEXT NOT NULL DEFAULT '';",
];

/// Advisory lock key (`"lgrsmigr"`) serializing schema setup across server instances starting
/// together on one database: concurrent `CREATE … IF NOT EXISTS` is not safe in Postgres (two
/// sessions can both pass the check and one fails on `pg_type`/`pg_class` unique indexes).
pub(crate) const MIGRATION_LOCK: i64 = 0x6c67_7273_6d69_6772;

/// A Postgres error with the server's message, detail and SQLSTATE (not just `db error`).
pub(crate) fn pg_error(e: &tokio_postgres::Error) -> String {
    match e.as_db_error() {
        Some(d) => {
            let mut s = format!(
                "{}: {} (SQLSTATE {})",
                d.severity(),
                d.message(),
                d.code().code()
            );
            if let Some(detail) = d.detail() {
                s.push_str(&format!("; detail: {detail}"));
            }
            s
        }
        None => e.to_string(),
    }
}

/// Run `f` holding the migration lock on `client`'s session. A session-level lock (not a
/// transaction lock): `CREATE INDEX CONCURRENTLY` cannot run inside a transaction. Released
/// whether `f` succeeds or not (and by Postgres if the session ends).
pub(crate) async fn with_migration_lock<T>(
    client: &tokio_postgres::Client,
    f: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    // polled with `pg_try_advisory_lock`, not a blocking `pg_advisory_lock`: a session blocked in
    // that statement holds a snapshot, and the lock holder's `CREATE INDEX CONCURRENTLY` waits
    // for every such snapshot to end — a deadlock
    let mut delay = std::time::Duration::from_millis(20);
    loop {
        let row = client
            .query_one("SELECT pg_try_advisory_lock($1)", &[&MIGRATION_LOCK])
            .await
            .map_err(|e| format!("migration lock: {}", pg_error(&e)))?;
        if row.get::<_, bool>(0) {
            break;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(std::time::Duration::from_millis(500));
    }
    let r = f.await;
    let _ = client
        .execute("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK])
        .await;
    r
}

/// Run `f` (setup on other connections, e.g. the store's) holding the migration lock on a
/// connection of its own.
/// `permit`: the connection's count in the process's connection budget, if any.
pub async fn migration_locked<T>(
    uri: &str,
    permit: Option<quantum_agent_checkpoint_postgres::budget::Permit>,
    f: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let c = connect_one(uri, permit).await?;
    with_migration_lock(&c, f).await
}

/// Apply `migs` not yet recorded in `table` (`v` = position in the list), holding the
/// migration lock.
async fn apply(
    client: &tokio_postgres::Client,
    table: &str,
    migs: &[&str],
    create_table_first: bool,
) -> Result<(), String> {
    with_migration_lock(
        client,
        apply_unlocked(client, table, migs, create_table_first),
    )
    .await
}

async fn apply_unlocked(
    client: &tokio_postgres::Client,
    table: &str,
    migs: &[&str],
    create_table_first: bool,
) -> Result<(), String> {
    let e = |e: tokio_postgres::Error| format!("migration: {}", pg_error(&e));
    if create_table_first {
        client
            .batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS {table} (v INTEGER PRIMARY KEY)"
            ))
            .await
            .map_err(e)?;
    } else {
        // upstream's first migration creates the version table itself
        client.batch_execute(migs[0]).await.map_err(e)?;
    }
    let row = client
        .query_one(&format!("SELECT COALESCE(MAX(v), -1) FROM {table}"), &[])
        .await
        .map_err(e)?;
    let current: i32 = row.get(0);
    for (v, sql) in migs.iter().enumerate().skip((current + 1).max(0) as usize) {
        client.batch_execute(sql).await.map_err(e)?;
        client
            .execute(
                &format!("INSERT INTO {table} (v) VALUES ($1) ON CONFLICT DO NOTHING"),
                &[&(v as i32)],
            )
            .await
            .map_err(e)?;
    }
    Ok(())
}

/// A dialed connection's driver: the plaintext and TLS streams differ in type, so the caller's
/// task drives this (the TLS branch only under the `tls` feature; the raw branch the no-TLS
/// `tokio_postgres::connect` exactly).
pub enum PgConn {
    /// The plaintext connection (`sslmode=disable`, or the feature-less `postgres` build).
    Raw(tokio_postgres::Connection<Socket, tokio_postgres::tls::NoTlsStream>),
    /// The verified-TLS connection (`tls` feature).
    #[cfg(feature = "tls")]
    Tls(tokio_postgres::Connection<Socket, quantum_agent_checkpoint_postgres::tls::PgTlsStream>),
}

impl PgConn {
    /// The connection's next backend message ([`tokio_postgres::Connection::poll_message`]).
    pub fn poll_message(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<tokio_postgres::AsyncMessage, tokio_postgres::Error>>> {
        match self {
            PgConn::Raw(c) => c.poll_message(cx),
            #[cfg(feature = "tls")]
            PgConn::Tls(c) => c.poll_message(cx),
        }
    }
}

impl std::future::Future for PgConn {
    type Output = Result<(), tokio_postgres::Error>;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match &mut *self {
            PgConn::Raw(c) => std::pin::Pin::new(c).poll(cx),
            #[cfg(feature = "tls")]
            PgConn::Tls(c) => std::pin::Pin::new(c).poll(cx),
        }
    }
}

async fn connect_one(
    uri: &str,
    permit: Option<quantum_agent_checkpoint_postgres::budget::Permit>,
) -> Result<tokio_postgres::Client, String> {
    let (client, conn) = {
        #[cfg(feature = "tls")]
        {
            connect_tls_one(uri).await?
        }
        #[cfg(not(feature = "tls"))]
        {
            let (client, conn) = tokio_postgres::connect(uri, NoTls)
                .await
                .map_err(|e| format!("connect: {e}"))?;
            (client, crate::pg::PgConn::Raw(conn))
        }
    };
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(e) = conn.await {
            tracing::warn!(error = %e, "postgres connection closed");
        }
    });
    Ok(client)
}

/// Create or upgrade the checkpointer tables.
/// `permit`: the connection's count in the process's connection budget, if any.
pub async fn migrate_checkpointer(
    uri: &str,
    permit: Option<quantum_agent_checkpoint_postgres::budget::Permit>,
) -> Result<(), String> {
    let c = connect_one(uri, permit).await?;
    with_migration_lock(&c, async {
        apply_unlocked(&c, "checkpoint_migrations", CHECKPOINT_MIGRATIONS, false).await?;
        drop_thread_id_indexes(&c).await
    })
    .await
}

async fn drop_thread_id_indexes(c: &tokio_postgres::Client) -> Result<(), String> {
    for idx in THREAD_ID_INDEXES {
        match c
            .batch_execute(&format!("DROP INDEX CONCURRENTLY IF EXISTS {idx}"))
            .await
        {
            Err(e)
                if e.code() == Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) =>
            {
                tracing::warn!(index = idx, "kept: dropping it needs the table's owner");
            }
            r => r.map_err(|e| format!("migration: {}", pg_error(&e)))?,
        }
    }
    Ok(())
}

/// [`MetaStore`] in Postgres.
pub struct PgMeta {
    pool: Pool,
    saver_pool: std::sync::Arc<SaverPool>,
    /// Under a shared budget ([`PgMeta::connect_budgeted`]): the pool as a budget member (the
    /// budget holds it weakly).
    _member: Option<std::sync::Arc<dyn quantum_agent_checkpoint_postgres::budget::Reclaim>>,
}

/// A connection from `pool`: the metrics' queued counter (`queued_total`) counts gets that found
/// no connection free (the pool's `waiting` was positive at the acquire).
async fn acquire(pool: &Pool) -> Result<deadpool_postgres::Object, deadpool_postgres::PoolError> {
    let waiting = pool.status().waiting;
    let c = pool.get().await?;
    if waiting > 0 {
        crate::metrics::PG_POOL_REQUESTS_QUEUED_TOTAL.add(1);
    }
    Ok(c)
}

struct SaverPool(Pool);

struct SaverConn(deadpool_postgres::Object);

impl quantum_agent_checkpoint_postgres::saver::SharedPool for SaverPool {
    fn get(
        &self,
    ) -> futures::future::BoxFuture<
        '_,
        Result<
            Box<dyn quantum_agent_checkpoint_postgres::saver::PooledConn>,
            tokio_postgres::Error,
        >,
    > {
        Box::pin(async move {
            match acquire(&self.0).await {
                Ok(c) => Ok(Box::new(SaverConn(c))
                    as Box<dyn quantum_agent_checkpoint_postgres::saver::PooledConn>),
                Err(deadpool_postgres::PoolError::Backend(e)) => Err(e),
                // no connection in time: reported as tokio-postgres's timeout, a transient error
                Err(_) => {
                    crate::metrics::PG_POOL_REQUESTS_ERRORS_TOTAL.add(1);
                    Err(tokio_postgres::Error::__private_api_timeout())
                }
            }
        })
    }
}

impl quantum_agent_checkpoint_postgres::saver::PooledConn for SaverConn {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }

    fn prepare_cached<'a>(
        &'a self,
        sql: &'a str,
        types: &'a [tokio_postgres::types::Type],
    ) -> futures::future::BoxFuture<'a, Result<tokio_postgres::Statement, tokio_postgres::Error>>
    {
        Box::pin(self.0.prepare_typed_cached(sql, types))
    }
}

/// Whether a Postgres error is worth retrying: the connection is gone or refused (the server
/// restarting, a network blip), the server is shutting down or starting (`57P01`–`57P03`),
/// connection exceptions (class `08`), serialization failures and deadlocks (`40001`,
/// `40P01`) — psycopg's `OperationalError` family the reference retries.
pub(crate) fn is_transient(e: &tokio_postgres::Error) -> bool {
    if e.is_closed() {
        return true;
    }
    match e.as_db_error() {
        Some(d) => {
            let c = d.code().code();
            c.starts_with("08")
                || matches!(c, "57P01" | "57P02" | "57P03" | "40001" | "40P01" | "53300")
        }
        // no server answer: an I/O or connect error (refused, reset, name resolution)
        None => {
            let mut src = std::error::Error::source(e);
            while let Some(s) = src {
                if s.is::<std::io::Error>() {
                    return true;
                }
                src = s.source();
            }
            // tokio-postgres's timeout kind: no connection in time (the shared budget's permit
            // wait or the dial, [`BudgetConnect`]) — the database unreachable or saturated
            let m = e.to_string();
            m.contains("connect") || m.contains("timeout waiting for server")
        }
    }
}

impl From<tokio_postgres::Error> for DbError {
    fn from(e: tokio_postgres::Error) -> Self {
        DbError::new(format!("postgres: {}", pg_error(&e)), is_transient(&e))
    }
}

impl From<deadpool_postgres::PoolError> for DbError {
    fn from(e: deadpool_postgres::PoolError) -> Self {
        use deadpool_postgres::PoolError as P;
        match e {
            P::Backend(e) => e.into(),
            // no connection within the wait/create timeout: the database is unreachable or
            // saturated, both pass
            P::Timeout(_) => {
                crate::metrics::PG_POOL_REQUESTS_ERRORS_TOTAL.add(1);
                DbError::overloaded(format!("postgres pool: {e}"))
            }
            other => {
                crate::metrics::PG_POOL_REQUESTS_ERRORS_TOTAL.add(1);
                DbError::new(format!("postgres pool: {other}"), false)
            }
        }
    }
}

/// Retries of transient errors: exponential backoff from 50 ms to 1 s, for up to
/// [`RETRY_WINDOW`] per call (a Postgres restart takes a few seconds; longer outages fail the
/// call, and background work retries on its own schedule).
pub(crate) struct Backoff {
    start: std::time::Instant,
    delay: std::time::Duration,
    attempt: u32,
}

pub(crate) const RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

impl Backoff {
    pub(crate) fn new() -> Self {
        Backoff {
            start: std::time::Instant::now(),
            delay: std::time::Duration::from_millis(50),
            attempt: 0,
        }
    }

    /// Wait before retrying after `e`; `false` when `e` is not transient or the window is over.
    pub(crate) async fn retry(&mut self, e: &DbError, what: &str) -> bool {
        if !e.transient || self.start.elapsed() + self.delay > RETRY_WINDOW {
            return false;
        }
        self.attempt += 1;
        tracing::warn!(error = %e.message, attempt = self.attempt, op = what, "transient database error; retrying");
        tokio::time::sleep(self.delay).await;
        self.delay = (self.delay * 2).min(std::time::Duration::from_secs(1));
        true
    }
}

/// Evaluate `$body` (an expression awaiting one attempt, `DbResult<_>`), retrying transient
/// errors with [`Backoff`].
macro_rules! retrying {
    ($what:expr, $body:expr) => {{
        let mut backoff = Backoff::new();
        loop {
            match $body {
                Err(e) if backoff.retry(&e, $what).await => continue,
                r => break r,
            }
        }
    }};
}

/// A search parameter as a record is written ([`dumps`]: NUL as U+FFFD, which Postgres `jsonb`
/// accepts), so a filter with NUL matches what was stored.
fn without_nul<T: Serialize + DeserializeOwned>(v: &T) -> T {
    serde_json::from_str(&dumps(v)).expect("parameters parse")
}

/// A record's fields that upstream's core encodes as Go maps: it returns them with keys sorted
/// in reference responses; a run's `kwargs` stay in JSONB order.
fn sort_go_maps(v: &mut Value) {
    if let Value::Object(m) = v {
        for k in ["metadata", "values", "interrupts", "config", "context"] {
            if let Some(f) = m.get_mut(k) {
                f.sort_all_objects();
            }
        }
    }
}

/// Objects in JSONB's key order: shorter keys first, then bytewise.
fn jsonb_order(v: &mut Value) {
    match v {
        Value::Object(m) => {
            let mut kv: Vec<(String, Value)> = std::mem::take(m).into_iter().collect();
            kv.sort_by(|(a, _), (b, _)| (a.len(), a.as_bytes()).cmp(&(b.len(), b.as_bytes())));
            for (k, mut x) in kv {
                jsonb_order(&mut x);
                m.insert(k, x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(jsonb_order),
        _ => {}
    }
}

// Field orders of upstream's Postgres runtime answers: its core's messages as
// `langgraph_api.grpc.ops` turns them into dicts (`proto_to_thread`, `proto_to_assistant`,
// `proto_to_run` with `_proto_kwargs_to_dict`, `proto_to_cron` with `_payload_proto_to_dict`,
// `config_from_proto`). Fields a layout does not name follow in their own order.
const THREAD_LAYOUT: &[&str] = &[
    "thread_id",
    "created_at",
    "updated_at",
    "state_updated_at",
    "metadata",
    "config",
    "error",
    "status",
    "values",
    "interrupts",
    "run_priority",
    "fairness_group",
    "extracted",
    "ttl",
];
const ASSISTANT_LAYOUT: &[&str] = &[
    "assistant_id",
    "graph_id",
    "version",
    "created_at",
    "updated_at",
    "config",
    "context",
    "metadata",
    "name",
    "description",
];
const RUN_LAYOUT: &[&str] = &[
    "run_id",
    "thread_id",
    "assistant_id",
    "created_at",
    "updated_at",
    "status",
    "metadata",
    "kwargs",
    "multitask_strategy",
    "langsmith_session_name",
    "cancel_reason",
    "priority",
];
const KWARGS_LAYOUT: &[&str] = &[
    "input",
    "config",
    "context",
    "command",
    "stream_mode",
    "interrupt_before",
    "interrupt_after",
    "webhook",
    "feedback_keys",
    "temporary",
    "subgraphs",
    "resumable",
    "checkpoint_during",
    "durability",
];
const CRON_LAYOUT: &[&str] = &[
    "cron_id",
    "assistant_id",
    "thread_id",
    "on_run_completed",
    "end_time",
    "schedule",
    "timezone",
    "created_at",
    "updated_at",
    "user_id",
    "payload",
    "next_run_date",
    "metadata",
    "enabled",
];
const PAYLOAD_LAYOUT: &[&str] = &[
    "assistant_id",
    "input",
    "context",
    "metadata",
    "webhook",
    "config",
    "interrupt_before",
    "interrupt_after",
    "multitask_strategy",
];
const CONFIG_LAYOUT: &[&str] = &[
    "configurable",
    "tags",
    "metadata",
    "run_name",
    "max_concurrency",
    "recursion_limit",
];

fn laid_out(v: &mut Value, layout: &[&str]) {
    if let Value::Object(m) = v {
        let mut rest = std::mem::take(m);
        for k in layout {
            if let Some(x) = rest.shift_remove(*k) {
                m.insert((*k).into(), x);
            }
        }
        m.extend(rest);
    }
}

fn field_laid_out(v: &mut Value, field: &str, layout: &[&str]) {
    if let Some(f) = v.get_mut(field) {
        laid_out(f, layout);
    }
}

/// A value as `jsonb` stores it: NUL as U+FFFD (in strings and keys, as [`dumps`] writes it) and
/// no negative zero.
fn as_jsonb(v: &mut Value) {
    match v {
        Value::String(s) if s.contains('\0') => *s = s.replace('\0', "\u{fffd}"),
        Value::Number(n) if n.as_f64() == Some(0.0) && n.is_f64() => {
            *n = serde_json::Number::from_f64(0.0).expect("finite")
        }
        Value::Array(a) => a.iter_mut().for_each(as_jsonb),
        Value::Object(m) => {
            if m.keys().any(|k| k.contains('\0')) {
                *m = std::mem::take(m)
                    .into_iter()
                    .map(|(k, x)| (k.replace('\0', "\u{fffd}"), x))
                    .collect();
            }
            m.values_mut().for_each(as_jsonb);
        }
        _ => {}
    }
}

/// Numbers as upstream's core gives back the fields it decodes: each a float64 printed as Go's
/// `encoding/json` prints it, so an integral value below 1e21 reads back as an integer (`1.0` →
/// `1`, `-0.0` → `0`, `12345678901234567890` → `12345678901234567000`).
fn as_go_numbers(v: &mut Value) {
    match v {
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 1e21) {
                // `{f}` prints the shortest round-trip digits without an exponent, as Go's 'f' format does;
                // past 64 bits Python reads an integer orjson cannot print, so it stays a float
                *n = match format!("{f}") {
                    d if d.parse::<i64>().is_ok() => d.parse::<i64>().expect("parsed").into(),
                    d if d.parse::<u64>().is_ok() => d.parse::<u64>().expect("parsed").into(),
                    _ => serde_json::Number::from_f64(f).expect("finite"),
                };
            }
        }
        Value::Array(a) => a.iter_mut().for_each(as_go_numbers),
        Value::Object(m) => m.values_mut().for_each(as_go_numbers),
        _ => {}
    }
}

fn field_go_numbers(v: &mut Value, field: &str) {
    if let Some(f) = v.get_mut(field) {
        as_go_numbers(f);
    }
}

/// Only a config's `configurable` is decoded by the core; `config_from_proto` reads its other keys
/// as stored JSON.
fn config_go_numbers(v: &mut Value) {
    if let Some(c) = v.get_mut("config") {
        field_go_numbers(c, "configurable");
    }
}

/// A record as upstream's Postgres runtime answers a read or a write of it: values as `jsonb`
/// stores them, numbers in core-decoded fields as Go prints them, nested objects in JSONB key
/// order, Go-map fields sorted, each level in its layout.
pub(crate) fn as_read(v: &mut Value) {
    as_jsonb(v);
    field_go_numbers(v, "metadata");
    if let Value::Object(m) = v {
        m.values_mut().for_each(jsonb_order);
    }
    sort_go_maps(v);
    let Value::Object(m) = &*v else { return };
    let has = |k: &str| m.contains_key(k);
    let (cron, run, assistant, thread) = (
        has("cron_id"),
        has("run_id") && has("kwargs"),
        has("assistant_id") && has("graph_id"),
        has("thread_id") && has("state_updated_at"),
    );
    if cron {
        laid_out(v, CRON_LAYOUT);
        if let Some(p) = v.get_mut("payload") {
            laid_out(p, PAYLOAD_LAYOUT);
            field_laid_out(p, "config", CONFIG_LAYOUT);
            config_go_numbers(p);
        }
    } else if run {
        // the cancel action is the core's own state, not a field of its run
        if let Value::Object(m) = v {
            m.shift_remove("cancel_action");
        }
        laid_out(v, RUN_LAYOUT);
        if let Some(k) = v.get_mut("kwargs") {
            laid_out(k, KWARGS_LAYOUT);
            field_laid_out(k, "config", CONFIG_LAYOUT);
            config_go_numbers(k);
            // the metadata the core merged into the run's config
            if let Some(c) = k.get_mut("config") {
                field_go_numbers(c, "metadata");
            }
            field_go_numbers(k, "context");
        }
    } else if assistant {
        laid_out(v, ASSISTANT_LAYOUT);
        field_laid_out(v, "config", CONFIG_LAYOUT);
        config_go_numbers(v);
        field_go_numbers(v, "context");
    } else if thread {
        // upstream's Postgres threads always carry `error` and `interrupts` (table columns), even before any run ends
        if let Value::Object(m) = v {
            m.entry("error").or_insert(Value::Null);
            m.entry("interrupts").or_insert_with(|| json!({}));
        }
        laid_out(v, THREAD_LAYOUT);
    }
}

fn from_json<T: DeserializeOwned>(mut v: Value) -> Option<T> {
    sort_go_maps(&mut v);
    match serde_json::from_value(v) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::error!(error = %e, "unreadable record in postgres");
            None
        }
    }
}

fn stored<T: DeserializeOwned>(row: &tokio_postgres::Row) -> Option<T> {
    if let Some(doc) = row.get::<_, Option<Value>>("doc") {
        return from_json(doc);
    }
    let mut rec: Value = row.get("data");
    if let (Value::Object(m), Ok(Some(v))) = (&mut rec, row.try_get::<_, Option<Value>>("vals")) {
        m.insert("values".into(), v);
    }
    from_json(rec)
}

/// JSON parameters: as strings where the SQL casts them `::text`, else as JSONB.
fn json_params(
    sql: &str,
    params: &[Value],
) -> Vec<Box<dyn tokio_postgres::types::ToSql + Sync + Send>> {
    params
        .iter()
        .enumerate()
        .map(
            |(i, v)| -> Box<dyn tokio_postgres::types::ToSql + Sync + Send> {
                if sql.contains(&format!("${}::text", i + 1))
                    && let Value::String(s) = v
                {
                    Box::new(without_nul(s))
                } else {
                    Box::new(without_nul(v))
                }
            },
        )
        .collect()
}

type Params<'a> = &'a [&'a (dyn tokio_postgres::types::ToSql + Sync)];

/// One statement of a transaction, whose failure the reference answers with `detail`: its core
/// names the step of the operation that failed.
async fn step(
    tx: &deadpool_postgres::Transaction<'_>,
    sql: &str,
    params: Params<'_>,
    detail: impl FnOnce() -> String,
) -> DbResult<Vec<tokio_postgres::Row>> {
    async { tx.query(&tx.prepare_cached(sql).await?, params).await }
        .await
        .map_err(|e| DbError::from(e).during(detail))
}

/// The process's one Postgres connection budget, shared by the records pool (the checkpointer's
/// connections too) and the store, as upstream's server keeps all three on one pool of
/// `LANGGRAPH_POSTGRES_POOL_MAX_SIZE` connections (`langgraph_runtime_postgres.database`). At
/// least 4: the records pool and the store each keep one connection, and the start holds one
/// more for the checkpointer's migrations and one for the migration lock.
pub fn connection_budget(
    pool: usize,
) -> std::sync::Arc<quantum_agent_checkpoint_postgres::budget::ConnBudget> {
    quantum_agent_checkpoint_postgres::budget::ConnBudget::new(pool.max(4))
}

/// The most connections the store keeps (each pipelining concurrent queries): the pool size, at
/// most `QUANTUM_AGENT_PG_PIPELINE_CONNECTIONS` (default 10), counted in the process's one
/// connection budget ([`connection_budget`]).
pub fn pipelined_connections(pool: usize) -> usize {
    let cap = std::env::var("QUANTUM_AGENT_PG_PIPELINE_CONNECTIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(10);
    pool.min(cap).max(1)
}

/// Dials the records pool's connections under the shared budget: a permit first (waiting up to
/// `wait`, asking the other components for idle connections), held by the connection's driver
/// task until the connection ends.
struct BudgetConnect<T> {
    tls: T,
    budget: std::sync::Arc<quantum_agent_checkpoint_postgres::budget::ConnBudget>,
    id: usize,
    wait: std::time::Duration,
}

impl<T> deadpool_postgres::Connect for BudgetConnect<T>
where
    T: tokio_postgres::tls::MakeTlsConnect<Socket> + Clone + Sync + Send + 'static,
    T::Stream: Sync + Send,
    T::TlsConnect: Sync + Send,
    <T::TlsConnect as tokio_postgres::tls::TlsConnect<Socket>>::Future: Send,
{
    fn connect(
        &self,
        pg_config: &tokio_postgres::Config,
    ) -> futures::future::BoxFuture<
        '_,
        Result<(tokio_postgres::Client, tokio::task::JoinHandle<()>), tokio_postgres::Error>,
    > {
        let (tls, pg_config) = (self.tls.clone(), pg_config.clone());
        Box::pin(async move {
            let permit = self
                .budget
                .take(self.id, self.wait)
                .await
                .ok_or_else(tokio_postgres::Error::__private_api_timeout)?;
            let (client, conn) =
                tokio::time::timeout(std::time::Duration::from_secs(5), pg_config.connect(tls))
                    .await
                    .map_err(|_| tokio_postgres::Error::__private_api_timeout())??;
            Ok((
                client,
                quantum_agent_checkpoint_postgres::budget::spawn_counted(conn, Some(permit)),
            ))
        })
    }
}

/// The records pool as a budget member: gives up one idle pooled connection on request.
struct PoolMember(std::sync::Mutex<Option<Pool>>);

impl quantum_agent_checkpoint_postgres::budget::Reclaim for PoolMember {
    fn reclaim_idle(&self, idle: std::time::Duration) -> bool {
        let Some(pool) = self.0.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
            return false;
        };
        // the pool's idle connections only (`retain` does not see those handed out); one, and
        // never the last
        if pool.status().size <= 1 {
            return false;
        }
        let mut done = false;
        pool.retain(|_, m| {
            if !done && m.last_used() >= idle {
                done = true;
                return false;
            }
            true
        });
        done
    }
}

/// `QUANTUM_AGENT_CHECKPOINTER_POSTGRES_POOL_TIMEOUT_SECONDS` (upstream, default 15): how long a
/// call waits for a free pooled connection.
pub fn pool_timeout() -> std::time::Duration {
    let s = std::env::var("QUANTUM_AGENT_CHECKPOINTER_POSTGRES_POOL_TIMEOUT_SECONDS")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| *s > 0.0)
        .unwrap_or(15.0);
    std::time::Duration::from_secs_f64(s)
}

impl PgMeta {
    /// Connect with a pool of at most `pool` connections and apply the server's migrations.
    pub async fn connect(uri: &str, pool: usize) -> Result<Self, String> {
        let pg: tokio_postgres::Config = uri.parse().map_err(|e| format!("database uri: {e}"))?;
        let mgr = {
            #[cfg(feature = "tls")]
            {
                Manager::from_config(
                    pg,
                    quantum_agent_checkpoint_postgres::tls::PgTls::new(),
                    ManagerConfig {
                        recycling_method: RecyclingMethod::Fast,
                    },
                )
            }
            #[cfg(not(feature = "tls"))]
            {
                Manager::from_config(
                    pg,
                    NoTls,
                    ManagerConfig {
                        recycling_method: RecyclingMethod::Fast,
                    },
                )
            }
        };
        Self::with_manager(
            mgr,
            pool.max(2),
            Some(std::time::Duration::from_secs(5)),
            None,
        )
        .await
    }

    /// The records pool on `budget`, the process's one Postgres connection budget
    /// (upstream's single pool of `LANGGRAPH_POSTGRES_POOL_MAX_SIZE`, which the checkpointer and
    /// the store share): opened on demand, at most the budget's size, a new connection waiting
    /// up to `wait` for a permit (the other components asked for their idle connections
    /// meanwhile), idle ones given up when another component waits for a permit.
    pub async fn connect_budgeted(
        uri: &str,
        budget: std::sync::Arc<quantum_agent_checkpoint_postgres::budget::ConnBudget>,
        wait: std::time::Duration,
    ) -> Result<Self, String> {
        let pg: tokio_postgres::Config = uri.parse().map_err(|e| format!("database uri: {e}"))?;
        let id = budget.id();
        let connect = {
            #[cfg(feature = "tls")]
            {
                BudgetConnect {
                    tls: quantum_agent_checkpoint_postgres::tls::PgTls::new(),
                    budget: budget.clone(),
                    id,
                    wait,
                }
            }
            #[cfg(not(feature = "tls"))]
            {
                BudgetConnect {
                    tls: NoTls,
                    budget: budget.clone(),
                    id,
                    wait,
                }
            }
        };
        let mgr = Manager::from_connect(
            pg,
            connect,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        // the permit wait and the dial are bounded inside `BudgetConnect`
        let member = std::sync::Arc::new(PoolMember(std::sync::Mutex::new(None)));
        let meta = Self::with_manager(mgr, budget.max(), None, Some(member.clone())).await?;
        *member.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(meta.pool.clone());
        let weak: std::sync::Weak<dyn quantum_agent_checkpoint_postgres::budget::Reclaim> =
            std::sync::Arc::downgrade(
                &(member.clone()
                    as std::sync::Arc<dyn quantum_agent_checkpoint_postgres::budget::Reclaim>),
            );
        budget.join(id, weak);
        Ok(meta)
    }

    async fn with_manager(
        mgr: Manager,
        max: usize,
        create_timeout: Option<std::time::Duration>,
        member: Option<std::sync::Arc<PoolMember>>,
    ) -> Result<Self, String> {
        // bounded waits: an unreachable database fails calls (retried) instead of hanging them
        let pool = Pool::builder(mgr)
            .max_size(max)
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .wait_timeout(Some(pool_timeout()))
            .create_timeout(create_timeout)
            .recycle_timeout(Some(std::time::Duration::from_secs(5)))
            .build()
            .map_err(|e| format!("pool: {e}"))?;
        let c = pool.get().await.map_err(|e| format!("connect: {e}"))?;
        apply(&c, "lgs_migrations", META_MIGRATIONS, true).await?;
        let saver_pool = std::sync::Arc::new(SaverPool(pool.clone()));
        Ok(PgMeta {
            pool,
            saver_pool,
            _member: member.map(|m| {
                m as std::sync::Arc<dyn quantum_agent_checkpoint_postgres::budget::Reclaim>
            }),
        })
    }

    /// A connection from the pool: the metrics' queued counter (`queued_total`) counts gets
    /// that found no connection free (the pool's `waiting` was positive at the acquire), the
    /// errors counter is fed by the `PoolError` conversion.
    async fn acquire(&self) -> DbResult<deadpool_postgres::Object> {
        Ok(acquire(&self.pool).await?)
    }

    /// The records pool as the checkpointer's connections ([`PgSaver::on_pool`]): upstream's
    /// server runs its checkpointer on the one pool its records use.
    ///
    /// [`PgSaver::on_pool`]: quantum_agent_checkpoint_postgres::PgSaver::on_pool
    pub fn saver_pool(
        &self,
    ) -> std::sync::Arc<dyn quantum_agent_checkpoint_postgres::saver::SharedPool> {
        self.saver_pool.clone()
    }

    fn holds_checkpoints_of(&self, saver: &quantum_agent::checkpoint::base::Saver) -> bool {
        let Some(p) = saver.downcast_ref::<quantum_agent_checkpoint_postgres::PgSaver>() else {
            return false;
        };
        !p.is_shallow()
            && p.shared_pool().is_some_and(|sp| {
                std::ptr::addr_eq(
                    std::sync::Arc::as_ptr(sp),
                    std::sync::Arc::as_ptr(&self.saver_pool),
                )
            })
    }

    // statements are prepared once per connection (`prepare_cached`): one round trip per query
    async fn get_once<T: DeserializeOwned>(&self, sql: &str, id: &str) -> DbResult<Option<T>> {
        let c = self.acquire().await?;
        let st = c.prepare_cached(sql).await?;
        Ok(c.query_opt(&st, &[&id])
            .await?
            .and_then(|row| from_json(row.get(0))))
    }

    async fn get<T: DeserializeOwned>(&self, sql: &str, id: &str) -> DbResult<Option<T>> {
        retrying!("get", self.get_once(sql, id).await)
    }

    async fn list_once<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: Params<'_>,
    ) -> DbResult<Vec<T>> {
        let c = self.acquire().await?;
        let st = c.prepare_cached(sql).await?;
        Ok(c.query(&st, params)
            .await?
            .into_iter()
            .filter_map(|r| from_json(r.get(0)))
            .collect())
    }

    async fn list<T: DeserializeOwned>(&self, sql: &str, params: Params<'_>) -> DbResult<Vec<T>> {
        retrying!("list", self.list_once(sql, params).await)
    }

    async fn exec_once(&self, sql: &str, params: Params<'_>) -> DbResult<u64> {
        let c = self.acquire().await?;
        let st = c.prepare_cached(sql).await?;
        Ok(c.execute(&st, params).await?)
    }

    async fn exec(&self, sql: &str, params: Params<'_>) -> DbResult<u64> {
        retrying!("exec", self.exec_once(sql, params).await)
    }

    async fn rows(&self, sql: &str, params: Params<'_>) -> DbResult<Vec<tokio_postgres::Row>> {
        retrying!(
            "query",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(sql).await?;
                Ok::<_, DbError>(c.query(&st, params).await?)
            }
            .await
        )
    }

    async fn row_opt(
        &self,
        sql: &str,
        params: Params<'_>,
    ) -> DbResult<Option<tokio_postgres::Row>> {
        retrying!(
            "query",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(sql).await?;
                Ok::<_, DbError>(c.query_opt(&st, params).await?)
            }
            .await
        )
    }

    /// A query whose parameters are JSON values (`$n::jsonb`, or `$n::text` for strings).
    async fn query_json(&self, sql: &str, params: &[Value]) -> DbResult<Vec<tokio_postgres::Row>> {
        let boxed = json_params(sql, params);
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = boxed
            .iter()
            .map(|b| b.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync))
            .collect();
        // the SQL changes with the filter, so it is sent unprepared rather than cached once per filter shape
        retrying!(
            "query",
            async { Ok::<_, DbError>(self.acquire().await?.query(sql, &refs).await?) }.await
        )
    }

    /// A page whose `LIMIT` and `OFFSET` are the two parameters after `params`, its statement
    /// prepared once per connection, as upstream's core caches its assistant search.
    async fn page_json(
        &self,
        sql: &str,
        params: &[Value],
        limit: usize,
        offset: usize,
    ) -> DbResult<Vec<tokio_postgres::Row>> {
        let mut boxed = json_params(sql, params);
        boxed.push(Box::new(limit as i64));
        boxed.push(Box::new(offset as i64));
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = boxed
            .iter()
            .map(|b| b.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync))
            .collect();
        retrying!(
            "query",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(sql).await?;
                Ok::<_, DbError>(c.query(&st, &refs).await?)
            }
            .await
        )
    }

    async fn delete(&self, sql: &str, id: &str) -> DbResult<bool> {
        Ok(self.exec(sql, &[&id]).await? > 0)
    }

    /// Read-modify-write one record under its row lock; `write` stores the updated record.
    async fn modify<T, W>(
        &self,
        select: &str,
        id: &str,
        f: Modify<'_, T>,
        write: W,
    ) -> DbResult<Option<T>>
    where
        T: DeserializeOwned + Send,
        W: for<'a> Fn(
            &'a deadpool_postgres::Transaction<'a>,
            &'a T,
        )
            -> futures::future::BoxFuture<'a, Result<u64, tokio_postgres::Error>>,
    {
        retrying!(
            "modify",
            self.modify_once(select, id, &mut *f, &write).await
        )
    }

    async fn modify_once<T, W>(
        &self,
        select: &str,
        id: &str,
        f: Modify<'_, T>,
        write: &W,
    ) -> DbResult<Option<T>>
    where
        T: DeserializeOwned + Send,
        W: for<'a> Fn(
            &'a deadpool_postgres::Transaction<'a>,
            &'a T,
        )
            -> futures::future::BoxFuture<'a, Result<u64, tokio_postgres::Error>>,
    {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        let st = tx.prepare_cached(select).await?;
        let Some(row) = tx.query_opt(&st, &[&id]).await? else {
            return Ok(None);
        };
        let Some(mut rec) = from_json::<T>(row.get(0)) else {
            return Ok(None);
        };
        f(&mut rec);
        write(&tx, &rec).await?;
        tx.commit().await?;
        Ok(Some(rec))
    }

    async fn assistant_create_once(
        &self,
        a: &Assistant,
        versions: &[AssistantVersion],
    ) -> DbResult<()> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        let id = &a.assistant_id;
        step(&tx, ASSISTANT_UPSERT, &[id, &dumps(a)], || {
            format!("failed to insert assistant into database: {id}")
        })
        .await?;
        for v in versions {
            step(
                &tx,
                VERSION_INSERT_NEW,
                &[id, &(v.version as i32), &dumps(v)],
                || format!("failed to insert assistant version into database: {id}"),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// As the reference's patch: the record locked, the highest version read, the new version
    /// inserted, the record updated.
    async fn assistant_update_once(
        &self,
        id: &str,
        f: ModifyIf<'_, Assistant>,
    ) -> DbResult<Option<Assistant>> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        let row = step(&tx, "SELECT COALESCE(doc, data::json) FROM lgs_assistant WHERE assistant_id = $1 FOR UPDATE", &[&id], || format!("failed to get assistant {id}")).await?.pop();
        let Some(mut a) = row.and_then(|r| from_json::<Assistant>(r.get(0))) else {
            return Ok(None);
        };
        if !f(&mut a) {
            return Ok(None);
        }
        let max = step(
            &tx,
            "SELECT COALESCE(MAX(version), 0) FROM lgs_assistant_version WHERE assistant_id = $1",
            &[&id],
            || format!("failed to get max version for assistant {id}"),
        )
        .await?;
        a.version = i64::from(max[0].get::<_, i32>(0)) + 1;
        a.updated_at = crate::model::now();
        let v = a.current_version();
        step(
            &tx,
            VERSION_INSERT,
            &[&id, &(v.version as i32), &dumps(&v)],
            || format!("failed to insert assistant {id} version"),
        )
        .await?;
        step(&tx, ASSISTANT_UPDATE, &[&id, &dumps(&a)], || {
            format!("failed to update assistant {id}")
        })
        .await?;
        tx.commit().await?;
        Ok(Some(a))
    }

    /// As the reference's: the version read with its assistant, then the assistant updated.
    async fn assistant_set_latest_once(
        &self,
        id: &str,
        version: i64,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<SetLatest> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        let rows = step(
            &tx,
            "SELECT COALESCE(a.doc, a.data::json), COALESCE(v.doc, v.data::json) FROM lgs_assistant a
             LEFT JOIN lgs_assistant_version v ON v.assistant_id = a.assistant_id AND v.version = $2::int8
             WHERE a.assistant_id = $1 FOR UPDATE OF a",
            &[&id, &version],
            || format!("failed to get current version for assistant {id}"),
        )
        .await?;
        let Some(row) = rows.first() else {
            return Ok(SetLatest::NoAssistant);
        };
        let Some(mut a) = from_json::<Assistant>(row.get(0)).filter(|a| visible(a)) else {
            return Ok(SetLatest::NoAssistant);
        };
        let Some(v) = row
            .get::<_, Option<Value>>(1)
            .and_then(from_json::<AssistantVersion>)
        else {
            return Ok(SetLatest::NoVersion);
        };
        a.set_latest(v);
        step(&tx, ASSISTANT_UPDATE, &[&id, &dumps(&a)], || {
            format!("failed to update assistant {id} when setting latest version")
        })
        .await?;
        tx.commit().await?;
        Ok(SetLatest::Set(Box::new(a)))
    }

    async fn run_claim_once(&self, run: &Run, owner: &str, lease_secs: f64) -> DbResult<Claim> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        // one claim at a time per thread, across instances
        let Some(thread) = tx
            .query_opt(
                &tx.prepare_cached(concat!(
                    "SELECT ",
                    thread_rec!(),
                    " FROM lgs_thread WHERE thread_id = $1 FOR UPDATE"
                ))
                .await?,
                &[&run.thread_id],
            )
            .await?
        else {
            return Ok(Claim::Gone);
        };
        let rows = tx
            .query(
                &tx.prepare_cached("SELECT run_id, status, data->>'created_at', seq FROM lgs_run WHERE thread_id = $1 AND status IN ('pending', 'running') ORDER BY seq").await?,
                &[&run.thread_id],
            )
            .await?;
        let mine = rows.iter().find(|r| r.get::<_, String>(0) == run.run_id);
        let Some(mine) = mine.filter(|r| r.get::<_, String>(1) == "pending") else {
            return Ok(Claim::Gone);
        };
        let (my_at, my_seq): (String, i64) = (
            mine.get::<_, Option<String>>(2).unwrap_or_default(),
            mine.get(3),
        );
        let now = crate::model::now();
        let busy = rows.iter().any(|r| {
            let id: String = r.get(0);
            if id == run.run_id {
                return false;
            }
            let at: String = r.get::<_, Option<String>>(2).unwrap_or_default();
            r.get::<_, String>(1) == "running"
                || (at <= now && (at < my_at || (at == my_at && r.get::<_, i64>(3) < my_seq)))
        });
        if busy {
            return Ok(Claim::Busy);
        }
        let row = tx
            .query_one(
                &tx.prepare_cached(
                    "SELECT COALESCE(doc, data::json) FROM lgs_run WHERE run_id = $1",
                )
                .await?,
                &[&run.run_id],
            )
            .await?;
        let Some(mut r): Option<Run> = from_json(row.get(0)) else {
            return Ok(Claim::Gone);
        };
        r.status = RunStatus::Running;
        tx.execute(
            &tx.prepare_cached("UPDATE lgs_run SET status = 'running', data = $2::text::jsonb, doc = NULL, owner = $3, lease_until = now() + make_interval(secs => $4) WHERE run_id = $1").await?,
            &[&r.run_id, &dumps(&r), &owner, &lease_secs],
        )
        .await?;
        // the thread `busy` in the same commit (the claim's caller used to write it in a second one)
        if let Some(mut t) = from_json::<Thread>(thread.get(0))
            && t.status != crate::model::ThreadStatus::Busy
        {
            t.status = crate::model::ThreadStatus::Busy;
            let st = tx.prepare_cached(THREAD_UPSERT).await?;
            let (data, vals) = thread_parts(&t);
            tx.execute(&st, &[&t.thread_id, &data, &vals]).await?;
        }
        tx.commit().await?;
        Ok(Claim::Claimed(Box::new(r)))
    }

    async fn run_create_once(
        &self,
        r: &Run,
        owner: Option<(&str, f64)>,
        only_new: bool,
        ft: Modify<'_, Thread>,
    ) -> DbResult<bool> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        // the thread's row first, as the claim and the finish lock it
        let thread = step(
            &tx,
            concat!(
                "SELECT ",
                thread_rec!(),
                " FROM lgs_thread WHERE thread_id = $1 FOR UPDATE"
            ),
            &[&r.thread_id],
            || format!("failed to get thread {} from database", r.thread_id),
        )
        .await?
        .pop();
        let doc = dumps(r);
        let (o, l) = match owner {
            Some((o, l)) => (Some(o), Some(l)),
            None => (None, None),
        };
        let stored = async {
            Ok::<_, tokio_postgres::Error>(if only_new {
                tx.execute(
                    &tx.prepare_cached(RUN_INSERT_NEW).await?,
                    &[&r.run_id, &r.thread_id, &r.status.as_str(), &doc, &o, &l],
                )
                .await?
                    == 1
            } else {
                match owner {
                    Some((o, l)) => {
                        tx.execute(
                            &tx.prepare_cached(RUN_PUT_OWNED).await?,
                            &[&r.run_id, &r.thread_id, &r.status.as_str(), &doc, &o, &l],
                        )
                        .await?
                    }
                    None => {
                        tx.execute(
                            &tx.prepare_cached(RUN_UPSERT).await?,
                            &[&r.run_id, &r.thread_id, &r.status.as_str(), &doc],
                        )
                        .await?
                    }
                };
                true
            })
        }
        .await
        .map_err(|e| DbError::from(e).during(|| RUN_CREATE_FAILED.into()))?;
        if !stored {
            return Ok(false);
        }
        if let Some(mut t) = thread.and_then(|row| from_json::<Thread>(row.get(0))) {
            ft(&mut t);
            let (data, vals) = thread_parts(&t);
            step(&tx, THREAD_UPSERT, &[&t.thread_id, &data, &vals], || {
                format!("failed to patch thread {}", t.thread_id)
            })
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn run_finish_once(
        &self,
        thread_id: &str,
        run_id: &str,
        ft: Modify<'_, Thread>,
        fr: crate::meta::ModifyIf<'_, Run>,
        delete: bool,
        webhook: Option<&crate::meta::WebhookCall<'_>>,
    ) -> DbResult<Option<Option<Run>>> {
        let mut c = self.acquire().await?;
        let tx = c.transaction().await?;
        let thread = tx
            .query_opt(
                &tx.prepare_cached(concat!(
                    "SELECT ",
                    thread_rec!(),
                    " FROM lgs_thread WHERE thread_id = $1 FOR UPDATE"
                ))
                .await?,
                &[&thread_id],
            )
            .await?;
        let run = tx
            .query_opt(
                &tx.prepare_cached(
                    "SELECT COALESCE(doc, data::json) FROM lgs_run WHERE run_id = $1 FOR UPDATE",
                )
                .await?,
                &[&run_id],
            )
            .await?;
        let mut run: Option<Run> = run.and_then(|row| from_json(row.get(0)));
        if let Some(r) = &mut run
            && !fr(r)
        {
            // not this attempt's any more: nothing written (the transaction is rolled back)
            return Ok(None);
        }
        if let Some(mut t) = thread.and_then(|row| from_json::<Thread>(row.get(0))) {
            ft(&mut t);
            let st = tx.prepare_cached(THREAD_UPSERT).await?;
            let (data, vals) = thread_parts(&t);
            tx.execute(&st, &[&t.thread_id, &data, &vals]).await?;
        }
        if delete {
            if run.take().is_some() {
                tx.execute(
                    &tx.prepare_cached("DELETE FROM lgs_run WHERE run_id = $1")
                        .await?,
                    &[&run_id],
                )
                .await?;
            }
        } else if let Some(r) = &run {
            let st = tx.prepare_cached(RUN_UPSERT).await?;
            tx.execute(
                &st,
                &[&r.run_id, &r.thread_id, &r.status.as_str(), &dumps(r)],
            )
            .await?;
        }
        if let Some(w) = webhook {
            let body = serde_json::to_string(&(w.body)(run.as_ref())).unwrap_or_default();
            tx.execute(
                &tx.prepare_cached(
                    "INSERT INTO lgs_webhook (run_id, body, owner, lease_until) VALUES ($1, $2, $3, now() + make_interval(secs => $4))
                     ON CONFLICT (run_id) DO UPDATE SET body = EXCLUDED.body, owner = EXCLUDED.owner, lease_until = EXCLUDED.lease_until",
                )
                .await?,
                &[&run_id, &body, &w.owner, &w.lease_secs],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(Some(run))
    }
}

const ASSISTANT_GET: &str =
    "SELECT COALESCE(doc, data::json) FROM lgs_assistant WHERE assistant_id = $1";
const ASSISTANT_UPSERT: &str = "INSERT INTO lgs_assistant (assistant_id, data) VALUES ($1, $2::text::jsonb) ON CONFLICT (assistant_id) DO UPDATE SET data = EXCLUDED.data, doc = NULL";
const ASSISTANT_UPDATE: &str =
    "UPDATE lgs_assistant SET data = $2::text::jsonb, doc = NULL WHERE assistant_id = $1";
const VERSION_INSERT: &str = "INSERT INTO lgs_assistant_version (assistant_id, version, data) VALUES ($1, $2, $3::text::jsonb)";
const VERSION_INSERT_NEW: &str = "INSERT INTO lgs_assistant_version (assistant_id, version, data) VALUES ($1, $2, $3::text::jsonb) ON CONFLICT DO NOTHING";

const THREAD_UPSERT: &str =
    "INSERT INTO lgs_thread (thread_id, data, vals) VALUES ($1, $2::text::jsonb, $3::text::jsonb)
     ON CONFLICT (thread_id) DO UPDATE SET data = EXCLUDED.data, vals = EXCLUDED.vals, doc = NULL";

/// A copy's status, as upstream's copy sets it after inserting the record: busy only with a run
/// of its own active (else as the record was stored, [`Thread::copy_status`]).
const COPY_STATUS: &str = "UPDATE lgs_thread SET data = jsonb_set(data, '{status}', '\"busy\"')
     WHERE thread_id = $1 AND EXISTS (SELECT 1 FROM lgs_run WHERE thread_id = $1 AND status IN ('pending', 'running'))";

/// Set each copied checkpoint's metadata `thread_id` to its new thread.
const COPY_CHECKPOINTS_IDEMPOTENT: &str = "WITH a AS (
        INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, metadata)
        SELECT $2, checkpoint_ns, checkpoint_id, parent_checkpoint_id, type, checkpoint, jsonb_set(metadata, '{thread_id}', to_jsonb($2::text))
        FROM checkpoints WHERE thread_id = $1
        ON CONFLICT DO NOTHING),
     b AS (
        INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, version, type, blob)
        SELECT $2, checkpoint_ns, channel, version, type, blob FROM checkpoint_blobs WHERE thread_id = $1
        ON CONFLICT DO NOTHING)
     INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
     SELECT $2, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob FROM checkpoint_writes WHERE thread_id = $1
     ON CONFLICT DO NOTHING";

const DELETE_CHECKPOINTS: &str = "WITH a AS (DELETE FROM checkpoints WHERE thread_id = $1), b AS (DELETE FROM checkpoint_blobs WHERE thread_id = $1)
     DELETE FROM checkpoint_writes WHERE thread_id = $1";

/// The checkpoints run `$1` wrote, with their writes, on every thread (copies of its thread
/// included), as upstream's `Runs.delete` (`DELETE FROM checkpoints WHERE run_id IN (…)`); the
/// blobs stay, other checkpoints may reference them.
const DELETE_RUN_CHECKPOINTS: &str = "WITH d AS (DELETE FROM checkpoints WHERE metadata->>'run_id' = $1
        RETURNING thread_id, checkpoint_ns, checkpoint_id)
     DELETE FROM checkpoint_writes w USING d
     WHERE w.thread_id = d.thread_id AND w.checkpoint_ns = d.checkpoint_ns AND w.checkpoint_id = d.checkpoint_id";

fn thread_parts(t: &Thread) -> (String, Option<String>) {
    let mut m = match serde_json::to_value(t) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    let vals = m
        .shift_remove("values")
        .filter(|v| !v.is_null())
        .map(|v| dumps(&v));
    (dumps(&Value::Object(m)), vals)
}

/// The reference's answer when a run cannot be stored (its core's `Runs.Create`).
const RUN_CREATE_FAILED: &str = "cannot create run: failed to execute run creation";

const RUN_UPSERT: &str = "INSERT INTO lgs_run (run_id, thread_id, status, data) VALUES ($1, $2, $3, $4::text::jsonb)
     ON CONFLICT (run_id) DO UPDATE SET thread_id = EXCLUDED.thread_id, status = EXCLUDED.status, data = EXCLUDED.data, doc = NULL";
const RUN_PUT_OWNED: &str = "INSERT INTO lgs_run (run_id, thread_id, status, data, owner, lease_until)
     VALUES ($1, $2, $3, $4::text::jsonb, $5, now() + make_interval(secs => $6))
     ON CONFLICT (run_id) DO UPDATE SET thread_id = EXCLUDED.thread_id, status = EXCLUDED.status, data = EXCLUDED.data, doc = NULL,
     owner = EXCLUDED.owner, lease_until = EXCLUDED.lease_until";
const RUN_INSERT_NEW: &str = "INSERT INTO lgs_run (run_id, thread_id, status, data, owner, lease_until)
     VALUES ($1, $2, $3, $4::text::jsonb, $5, CASE WHEN $6::float8 IS NULL THEN NULL ELSE now() + make_interval(secs => $6::float8) END)
     ON CONFLICT (run_id) DO NOTHING";
const CRON_UPSERT: &str = "INSERT INTO lgs_cron (cron_id, data) VALUES ($1, $2::text::jsonb) ON CONFLICT (cron_id) DO UPDATE SET data = EXCLUDED.data, doc = NULL";

#[async_trait]
impl MetaStore for PgMeta {
    fn is_postgres_runtime(&self) -> bool {
        true
    }

    fn pool_status(&self) -> crate::meta::PoolStatus {
        let s = self.pool.status();
        crate::meta::PoolStatus {
            max: s.max_size,
            size: s.size,
            available: s.available,
            waiting: s.waiting,
        }
    }

    async fn ping(&self) -> Result<(), String> {
        let c = self.pool.get().await.map_err(|e| e.to_string())?;
        c.simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn assistant_get(&self, id: &str) -> DbResult<Option<Assistant>> {
        self.get(ASSISTANT_GET, id)
            .await
            .during(|| format!("failed to get assistant {id} from database"))
    }

    async fn assistant_and_thread(
        &self,
        assistant_id: &str,
        thread_id: &str,
    ) -> DbResult<(Option<Assistant>, Option<Thread>)> {
        let sql = format!(
            "SELECT ({ASSISTANT_GET}), (SELECT {} FROM lgs_thread WHERE thread_id = $2)",
            thread_rec!()
        );
        let row = retrying!(
            "get",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(&sql).await?;
                Ok::<_, DbError>(c.query_one(&st, &[&assistant_id, &thread_id]).await?)
            }
            .await
        )
        // The reference reads the assistant first, then the thread.
        .during(|| format!("failed to get assistant {assistant_id} from database"))?;
        Ok((
            row.get::<_, Option<Value>>(0).and_then(from_json),
            row.get::<_, Option<Value>>(1).and_then(from_json),
        ))
    }

    async fn assistant_create(
        &self,
        a: Assistant,
        versions: Vec<AssistantVersion>,
    ) -> DbResult<()> {
        let id = &a.assistant_id;
        retrying!(
            "assistant_create",
            self.assistant_create_once(&a, &versions).await
        )
        .during(|| format!("failed to insert assistant into database: {id}"))
    }

    async fn assistant_update(
        &self,
        id: &str,
        f: ModifyIf<'_, Assistant>,
    ) -> DbResult<Option<Assistant>> {
        retrying!(
            "assistant_update",
            self.assistant_update_once(id, &mut *f).await
        )
        .during(|| format!("failed to update assistant {id}"))
    }

    async fn assistant_versions(
        &self,
        id: &str,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<Option<Vec<AssistantVersion>>> {
        let row = self
            .row_opt(
                "SELECT COALESCE(a.doc, a.data::json), (SELECT json_agg(COALESCE(v.doc, v.data::json) ORDER BY v.version DESC) FROM lgs_assistant_version v WHERE v.assistant_id = a.assistant_id)
                 FROM lgs_assistant a WHERE a.assistant_id = $1",
                &[&id],
            )
            .await
            .during(|| format!("failed to get assistant {id} versions"))?;
        let Some(row) =
            row.filter(|r| from_json::<Assistant>(r.get(0)).is_some_and(|a| visible(&a)))
        else {
            return Ok(None);
        };
        Ok(Some(match row.get::<_, Option<Value>>(1) {
            Some(Value::Array(vs)) => vs.into_iter().filter_map(from_json).collect(),
            _ => Vec::new(),
        }))
    }

    async fn assistant_set_latest(
        &self,
        id: &str,
        version: i64,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<SetLatest> {
        retrying!(
            "assistant_set_latest",
            self.assistant_set_latest_once(id, version, visible).await
        )
        .during(|| format!("failed to update assistant {id} when setting latest version"))
    }

    async fn assistant_delete(&self, id: &str) -> DbResult<bool> {
        self.delete("DELETE FROM lgs_assistant WHERE assistant_id = $1", id)
            .await
    }

    async fn assistant_list(&self) -> DbResult<Vec<Assistant>> {
        self.list(
            "SELECT COALESCE(doc, data::json) FROM lgs_assistant ORDER BY seq",
            &[],
        )
        .await
    }

    async fn thread_get(&self, id: &str) -> DbResult<Option<Thread>> {
        self.get(
            concat!(
                "SELECT ",
                thread_rec!(),
                " FROM lgs_thread WHERE thread_id = $1"
            ),
            id,
        )
        .await
        .during(|| format!("failed to get thread {id} from database"))
    }

    async fn thread_metadata(&self, id: &str) -> DbResult<Option<serde_json::Map<String, Value>>> {
        self.get("SELECT COALESCE(doc->'metadata', (data->'metadata')::json) FROM lgs_thread WHERE thread_id = $1", id).await
    }

    async fn thread_put(&self, t: Thread) -> DbResult<()> {
        let (data, vals) = thread_parts(&t);
        self.exec(THREAD_UPSERT, &[&t.thread_id, &data, &vals])
            .await
            .map(drop)
    }

    async fn thread_insert_new(&self, t: Thread) -> DbResult<bool> {
        let sql = "INSERT INTO lgs_thread (thread_id, data, vals) VALUES ($1, $2::text::jsonb, $3::text::jsonb) ON CONFLICT (thread_id) DO NOTHING";
        let (data, vals) = thread_parts(&t);
        Ok(self.exec(sql, &[&t.thread_id, &data, &vals]).await? == 1)
    }

    async fn thread_modify(&self, id: &str, f: Modify<'_, Thread>) -> DbResult<Option<Thread>> {
        self.modify(
            concat!(
                "SELECT ",
                thread_rec!(),
                " FROM lgs_thread WHERE thread_id = $1 FOR UPDATE"
            ),
            id,
            f,
            |tx, t: &Thread| {
                Box::pin(async move {
                    let st = tx.prepare_cached(THREAD_UPSERT).await?;
                    let (data, vals) = thread_parts(t);
                    tx.execute(&st, &[&t.thread_id, &data, &vals]).await
                })
            },
        )
        .await
    }

    async fn thread_delete(&self, id: &str) -> DbResult<bool> {
        self.delete("DELETE FROM lgs_thread WHERE thread_id = $1", id)
            .await
    }

    async fn thread_copy_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        source: &str,
        t: Thread,
    ) -> DbResult<bool> {
        if !self.holds_checkpoints_of(saver) {
            return Ok(false);
        }
        let (data, vals) = thread_parts(&t);
        retrying!(
            "thread_copy",
            async {
                let mut c = self.acquire().await?;
                let tx = c.transaction().await?;
                step(&tx, THREAD_UPSERT, &[&t.thread_id, &data, &vals], || {
                    format!("failed to copy thread {source}")
                })
                .await?;
                step(&tx, COPY_STATUS, &[&t.thread_id], || {
                    format!("failed to set status of copied thread {source}")
                })
                .await?;
                step(
                    &tx,
                    COPY_CHECKPOINTS_IDEMPOTENT,
                    &[&source, &t.thread_id],
                    || format!("failed to copy checkpoint data for thread {source}"),
                )
                .await?;
                tx.commit().await?;
                Ok::<_, DbError>(true)
            }
            .await
        )
        .during(|| format!("failed to copy thread {source}"))
    }

    async fn thread_delete_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        id: &str,
    ) -> DbResult<Option<Vec<String>>> {
        if !self.holds_checkpoints_of(saver) {
            return Ok(None);
        }
        let mut runs_deleted_across_attempts: Vec<String> = Vec::new();
        retrying!(
            "thread_delete",
            async {
                let mut c = self.acquire().await?;
                let tx = c.transaction().await?;
                step(
                    &tx,
                    "DELETE FROM lgs_thread WHERE thread_id = $1",
                    &[&id],
                    || format!("failed to delete thread {id}"),
                )
                .await?;
                let deleted = step(
                    &tx,
                    "DELETE FROM lgs_run WHERE thread_id = $1 RETURNING run_id",
                    &[&id],
                    || format!("failed to delete runs for thread {id}"),
                )
                .await?;
                runs_deleted_across_attempts.extend(deleted.iter().map(|r| r.get::<_, String>(0)));
                step(&tx, DELETE_CHECKPOINTS, &[&id], || {
                    format!("failed to delete checkpoints for thread {id}")
                })
                .await?;
                tx.commit().await?;
                Ok::<_, DbError>(())
            }
            .await
        )
        .during(|| format!("failed to delete thread {id}"))?;
        Ok(Some(runs_deleted_across_attempts))
    }

    async fn thread_list(&self) -> DbResult<Vec<Thread>> {
        self.list(
            concat!("SELECT ", thread_rec!(), " FROM lgs_thread ORDER BY seq"),
            &[],
        )
        .await
    }

    async fn run_get(&self, run_id: &str) -> DbResult<Option<Run>> {
        self.get(
            "SELECT COALESCE(doc, data::json) FROM lgs_run WHERE run_id = $1",
            run_id,
        )
        .await
        .during(|| format!("failed to get run {run_id} from database"))
    }

    async fn run_put(&self, r: Run) -> DbResult<()> {
        self.exec(
            RUN_UPSERT,
            &[&r.run_id, &r.thread_id, &r.status.as_str(), &dumps(&r)],
        )
        .await
        .map(drop)
    }

    async fn run_modify(&self, run_id: &str, f: Modify<'_, Run>) -> DbResult<Option<Run>> {
        self.modify(
            "SELECT COALESCE(doc, data::json) FROM lgs_run WHERE run_id = $1 FOR UPDATE",
            run_id,
            f,
            |tx, r: &Run| {
                Box::pin(async move {
                    let st = tx.prepare_cached(RUN_UPSERT).await?;
                    tx.execute(
                        &st,
                        &[&r.run_id, &r.thread_id, &r.status.as_str(), &dumps(r)],
                    )
                    .await
                })
            },
        )
        .await
    }

    async fn run_delete(&self, run_id: &str) -> DbResult<bool> {
        self.delete("DELETE FROM lgs_run WHERE run_id = $1", run_id)
            .await
    }

    async fn run_list(&self, thread_id: &str) -> DbResult<Vec<Run>> {
        self.list(
            "SELECT COALESCE(doc, data::json) FROM lgs_run WHERE thread_id = $1 ORDER BY seq",
            &[&thread_id],
        )
        .await
    }

    /// The run joined with its thread, as upstream's `Runs.get`: an unreadable thread fails the read.
    async fn run_of_thread(&self, thread_id: &str, run_id: &str) -> DbResult<Option<Run>> {
        let sql = "SELECT COALESCE(r.doc, r.data::json) FROM lgs_run r JOIN lgs_thread t USING (thread_id) WHERE r.run_id = $1 AND r.thread_id = $2";
        retrying!(
            "get",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(sql).await?;
                Ok::<_, DbError>(
                    c.query_opt(&st, &[&run_id, &thread_id])
                        .await?
                        .and_then(|row| from_json(row.get(0))),
                )
            }
            .await
        )
        .during(|| format!("failed to get run {run_id} from database"))
    }

    async fn thread_runs(&self, thread_id: &str) -> DbResult<Option<Vec<Run>>> {
        let sql = "SELECT COALESCE(r.doc, r.data::json) FROM lgs_thread t LEFT JOIN lgs_run r USING (thread_id) WHERE t.thread_id = $1 ORDER BY r.seq";
        let rows = retrying!(
            "list",
            async {
                let c = self.acquire().await?;
                let st = c.prepare_cached(sql).await?;
                Ok::<_, DbError>(c.query(&st, &[&thread_id]).await?)
            }
            .await
        )?;
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            rows.into_iter()
                .filter_map(|r| r.get::<_, Option<Value>>(0).and_then(from_json))
                .collect(),
        ))
    }

    async fn run_delete_with_checkpoints(
        &self,
        saver: &quantum_agent::checkpoint::base::Saver,
        thread_id: &str,
        run_id: &str,
    ) -> DbResult<bool> {
        if !self.holds_checkpoints_of(saver) {
            return Ok(false);
        }
        retrying!(
            "run_delete",
            async {
                let mut c = self.acquire().await?;
                let tx = c.transaction().await?;
                step(&tx, DELETE_RUN_CHECKPOINTS, &[&run_id], || {
                    format!("failed to delete checkpoint data for run {run_id}")
                })
                .await?;
                step(
                    &tx,
                    "DELETE FROM lgs_run WHERE run_id = $1 AND thread_id = $2",
                    &[&run_id, &thread_id],
                    || format!("failed to delete run {run_id} from database"),
                )
                .await?;
                tx.commit().await?;
                Ok::<_, DbError>(())
            }
            .await
        )
        .during(|| format!("failed to delete run {run_id} from database"))?;
        Ok(true)
    }

    async fn run_list_active(&self) -> DbResult<Vec<Run>> {
        self.list("SELECT COALESCE(doc, data::json) FROM lgs_run WHERE status IN ('pending', 'running') ORDER BY seq", &[]).await
    }

    async fn assistant_runs_in_flight(&self, assistant_id: &str) -> DbResult<Vec<Run>> {
        self.list(
            "SELECT COALESCE(r.doc, r.data::json) FROM lgs_run r JOIN lgs_thread USING (thread_id)
             WHERE r.status IN ('pending', 'running') AND COALESCE(r.doc, r.data::json)->>'assistant_id' = $1 ORDER BY r.seq",
            &[&assistant_id],
        )
        .await
    }

    async fn cron_get(&self, id: &str) -> DbResult<Option<Cron>> {
        self.get(
            "SELECT COALESCE(doc, data::json) FROM lgs_cron WHERE cron_id = $1",
            id,
        )
        .await
        .during(|| format!("failed to get cron {id} from database"))
    }

    async fn cron_put(&self, c: Cron) -> DbResult<()> {
        self.exec(CRON_UPSERT, &[&c.cron_id, &dumps(&c)])
            .await
            .map(drop)
    }

    async fn cron_modify(&self, id: &str, f: Modify<'_, Cron>) -> DbResult<Option<Cron>> {
        self.modify(
            "SELECT COALESCE(doc, data::json) FROM lgs_cron WHERE cron_id = $1 FOR UPDATE",
            id,
            f,
            |tx, c: &Cron| {
                Box::pin(async move {
                    tx.execute(
                        &tx.prepare_cached(CRON_UPSERT).await?,
                        &[&c.cron_id, &dumps(c)],
                    )
                    .await
                })
            },
        )
        .await
    }

    async fn cron_delete(&self, id: &str) -> DbResult<bool> {
        self.delete("DELETE FROM lgs_cron WHERE cron_id = $1", id)
            .await
    }

    async fn cron_list(&self) -> DbResult<Vec<Cron>> {
        self.list(
            "SELECT COALESCE(doc, data::json) FROM lgs_cron ORDER BY seq",
            &[],
        )
        .await
    }

    /// As upstream's Postgres runtime: one statement, no count, more matches assumed when the
    /// page is full, ties by `thread_id` desc.
    async fn thread_search(&self, q: &ThreadQuery) -> DbResult<(Vec<Thread>, bool)> {
        let (full, params) = thread_search_sql(q);
        let rows = self
            .query_json(&full, &params)
            .await
            .during(|| "failed to search threads".into())?;
        let more = q.limit > 0 && rows.len() == q.limit;
        Ok((rows.iter().filter_map(stored).collect(), more))
    }

    async fn thread_count(&self, q: &ThreadQuery) -> DbResult<usize> {
        let (sql, params) = thread_where(q);
        let rows = self
            .query_json(
                &format!("SELECT COUNT(*) FROM lgs_thread WHERE {sql}"),
                &params,
            )
            .await
            .during(|| "failed to count threads".into())?;
        Ok(rows
            .first()
            .map(|r| r.get::<_, i64>(0) as usize)
            .unwrap_or(0))
    }

    /// As upstream's Postgres runtime: one statement, no versions, more matches assumed when the
    /// page is full.
    async fn assistant_search(&self, q: &AssistantQuery) -> DbResult<(Vec<Assistant>, bool)> {
        let (sql, params) = assistant_where(q);
        let order = match q.sort_by.as_str() {
            k @ ("assistant_id" | "graph_id" | "name" | "created_at" | "updated_at") => {
                format!("data->>'{k}' {}, seq", if q.desc { "DESC" } else { "ASC" })
            }
            _ => "seq".into(),
        };
        let n = params.len();
        let full = format!(
            "SELECT doc, data FROM lgs_assistant WHERE {sql} ORDER BY {order} LIMIT ${} OFFSET ${}",
            n + 1,
            n + 2
        );
        let rows = self
            .page_json(&full, &params, q.limit, q.offset)
            .await
            .during(|| "failed to search assistants".into())?;
        let more = q.limit > 0 && rows.len() == q.limit;
        Ok((rows.iter().filter_map(stored).collect(), more))
    }

    async fn assistant_count(&self, q: &AssistantQuery) -> DbResult<usize> {
        let (sql, params) = assistant_where(q);
        let rows = self
            .query_json(
                &format!("SELECT COUNT(*) FROM lgs_assistant WHERE {sql}"),
                &params,
            )
            .await
            .during(|| "failed to count assistants".into())?;
        Ok(rows
            .first()
            .map(|r| r.get::<_, i64>(0) as usize)
            .unwrap_or(0))
    }

    async fn threads_of_assistant(&self, assistant_id: &str) -> DbResult<Vec<Thread>> {
        self.list(
            concat!(
                "SELECT ",
                thread_rec!(),
                " FROM lgs_thread WHERE data->'metadata'->>'assistant_id' = $1 ORDER BY seq"
            ),
            &[&assistant_id],
        )
        .await
    }

    async fn cron_claim(&self, id: &str, due: &str, next: &str) -> DbResult<bool> {
        let n = self
            .exec(
                "UPDATE lgs_cron SET data = jsonb_set(data, '{next_run_date}', to_jsonb($3::text)), doc = NULL WHERE cron_id = $1 AND data->>'next_run_date' = $2",
                &[&id, &due, &next],
            )
            .await?;
        Ok(n == 1)
    }

    async fn run_claim(&self, run: &Run, owner: &str, lease_secs: f64) -> DbResult<Claim> {
        retrying!(
            "run_claim",
            self.run_claim_once(run, owner, lease_secs).await
        )
    }

    async fn run_create(
        &self,
        r: Run,
        owner: Option<(&str, f64)>,
        only_new: bool,
        ft: Modify<'_, Thread>,
    ) -> DbResult<bool> {
        retrying!(
            "run_create",
            self.run_create_once(&r, owner, only_new, &mut *ft).await
        )
        .during(|| RUN_CREATE_FAILED.into())
    }

    async fn run_finish(
        &self,
        thread_id: &str,
        run_id: &str,
        ft: Modify<'_, Thread>,
        fr: crate::meta::ModifyIf<'_, Run>,
        delete: bool,
        webhook: Option<&crate::meta::WebhookCall<'_>>,
    ) -> DbResult<Option<Option<Run>>> {
        retrying!(
            "run_finish",
            self.run_finish_once(thread_id, run_id, &mut *ft, &mut *fr, delete, webhook)
                .await
        )
    }

    async fn take_webhooks(
        &self,
        owner: &str,
        lease_secs: f64,
        limit: i64,
    ) -> DbResult<Vec<(String, Value)>> {
        let rows = self
            .rows(
                "WITH c AS (SELECT run_id FROM lgs_webhook WHERE lease_until < now() ORDER BY lease_until LIMIT $3 FOR UPDATE SKIP LOCKED)
                 UPDATE lgs_webhook w SET owner = $1, lease_until = now() + make_interval(secs => $2)
                 FROM c WHERE w.run_id = c.run_id RETURNING w.run_id, w.body",
                &[&owner, &lease_secs, &limit],
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| Some((r.get(0), serde_json::from_str(r.get::<_, &str>(1)).ok()?)))
            .collect())
    }

    async fn renew_webhooks(
        &self,
        owner: &str,
        run_ids: &[String],
        lease_secs: f64,
    ) -> DbResult<()> {
        let ids: Vec<String> = run_ids.to_vec();
        self.exec("UPDATE lgs_webhook SET lease_until = now() + make_interval(secs => $3) WHERE owner = $1 AND run_id = ANY($2)", &[&owner, &ids, &lease_secs])
            .await
            .map(drop)
    }

    async fn webhook_done(&self, run_id: &str) -> DbResult<()> {
        self.exec("DELETE FROM lgs_webhook WHERE run_id = $1", &[&run_id])
            .await
            .map(drop)
    }

    async fn run_insert_new(&self, r: Run, owner: Option<(&str, f64)>) -> DbResult<bool> {
        let (owner, lease) = match owner {
            Some((o, l)) => (Some(o), Some(l)),
            None => (None, None),
        };
        let doc = dumps(&r);
        Ok(self
            .exec(
                RUN_INSERT_NEW,
                &[
                    &r.run_id,
                    &r.thread_id,
                    &r.status.as_str(),
                    &doc,
                    &owner,
                    &lease,
                ],
            )
            .await?
            == 1)
    }

    async fn run_put_owned(&self, r: Run, owner: &str, lease_secs: f64) -> DbResult<()> {
        let doc = dumps(&r);
        self.exec(
            RUN_PUT_OWNED,
            &[
                &r.run_id,
                &r.thread_id,
                &r.status.as_str(),
                &doc,
                &owner,
                &lease_secs,
            ],
        )
        .await
        .map(drop)
    }

    async fn renew_leases(&self, owner: &str, run_ids: &[String], lease_secs: f64) -> DbResult<()> {
        let ids: Vec<String> = run_ids.to_vec();
        self.exec(
            "UPDATE lgs_run SET lease_until = now() + make_interval(secs => $3::float8)
             WHERE owner = $1 AND run_id = ANY($2) AND lease_until < now() + make_interval(secs => $3::float8 / 2)",
            &[&owner, &ids, &lease_secs],
        )
        .await
        .map(drop)
    }

    async fn release_lease(&self, run_id: &str) -> DbResult<()> {
        self.exec(
            "UPDATE lgs_run SET owner = NULL, lease_until = NULL WHERE run_id = $1",
            &[&run_id],
        )
        .await
        .map(drop)
    }

    async fn release_pending(&self, owner: &str) -> DbResult<()> {
        self.exec("UPDATE lgs_run SET owner = NULL, lease_until = NULL WHERE owner = $1 AND status = 'pending'", &[&owner]).await.map(drop)
    }

    async fn expired_runs(&self) -> DbResult<Vec<Run>> {
        self.list("SELECT COALESCE(doc, data::json) FROM lgs_run WHERE status IN ('pending', 'running') AND (owner IS NULL OR lease_until < now()) ORDER BY seq", &[]).await
    }

    async fn run_take(&self, run_id: &str, owner: &str, lease_secs: f64) -> DbResult<Option<Run>> {
        let row = self
            .row_opt(
                "UPDATE lgs_run SET owner = $2, lease_until = now() + make_interval(secs => $3)
                 WHERE run_id = $1 AND status IN ('pending', 'running') AND (owner IS NULL OR lease_until < now()) RETURNING COALESCE(doc, data::json)",
                &[&run_id, &owner, &lease_secs],
            )
            .await?;
        Ok(row.and_then(|row| from_json(row.get(0))))
    }

    async fn take_expired(
        &self,
        owner: &str,
        lease_secs: f64,
        skip: &[String],
    ) -> DbResult<Vec<Run>> {
        // one statement: rows another taker (or a claim) holds are skipped, not waited for — the
        // other taker owns them now, or they are taken at the next pass if still expired
        let skip: Vec<String> = skip.to_vec();
        let mut rows = self
            .rows(
                "WITH c AS (
                    SELECT run_id FROM lgs_run
                    WHERE status IN ('pending', 'running') AND (owner IS NULL OR lease_until < now()) AND NOT (run_id = ANY($3))
                    FOR UPDATE SKIP LOCKED
                 )
                 UPDATE lgs_run r SET owner = $1, lease_until = now() + make_interval(secs => $2)
                 FROM c WHERE r.run_id = c.run_id
                 RETURNING r.seq, COALESCE(r.doc, r.data::json)",
                &[&owner, &lease_secs, &skip],
            )
            .await?;
        // queue order (`expired_runs`' `ORDER BY seq`): `RETURNING` keeps none
        rows.sort_by_key(|r| r.get::<_, i64>(0));
        Ok(rows
            .into_iter()
            .filter_map(|r| from_json(r.get(1)))
            .collect())
    }
}

fn thread_search_sql(q: &ThreadQuery) -> (String, Vec<Value>) {
    let (sql, params) = thread_where(q);
    let dir = if q.desc { "DESC" } else { "ASC" };
    let order = match q.sort_by.as_str() {
        // ISO 8601 timestamps order bytewise as they compare; ids and statuses may not
        k @ ("updated_at" | "state_updated_at") => format!("(data->>'{k}') COLLATE \"C\" {dir}"),
        k @ ("thread_id" | "status") => format!("data->>'{k}' {dir}"),
        // `created_at`, upstream's Postgres default; this exact expression is what
        // `lgs_thread_created_idx` and `lgs_thread_status_created_idx` index
        _ => format!("(data->>'created_at') COLLATE \"C\" {dir}"),
    };
    (
        format!(
            "SELECT doc, data, vals FROM lgs_thread WHERE {sql} ORDER BY {order}, thread_id DESC LIMIT {} OFFSET {}",
            q.limit, q.offset
        ),
        params,
    )
}

fn thread_where(q: &ThreadQuery) -> (String, Vec<Value>) {
    let mut params: Vec<Value> = Vec::new();
    let mut w: Vec<String> = Vec::new();
    if let Some(m) = &q.metadata {
        params.push(m.clone());
        w.push(format!("data->'metadata' @> ${}::jsonb", params.len()));
    }
    if let Some(v) = &q.values {
        params.push(v.clone());
        let n = params.len();
        w.push(format!("((doc IS NULL AND vals @> ${n}::jsonb) OR (doc IS NOT NULL AND (doc->'values')::jsonb @> ${n}::jsonb))"));
    }
    if let Some(st) = &q.status {
        params.push(Value::String(st.clone()));
        w.push(format!("data->>'status' = ${}::text", params.len()));
    }
    if let Some(ids) = &q.ids {
        params.push(Value::Array(
            ids.iter().map(|i| Value::String(i.clone())).collect(),
        ));
        // on the key column rather than jsonb containment, so a few ids are read through
        // `lgs_thread_pkey` (upstream: `thread_pkey`)
        w.push(format!(
            "thread_id = ANY(ARRAY(SELECT jsonb_array_elements_text(${}::jsonb)))",
            params.len()
        ));
    }
    if let Some(f) = &q.auth {
        w.push(auth_sql("(data->'metadata')", f, &mut params));
    }
    (
        if w.is_empty() {
            "true".into()
        } else {
            w.join(" AND ")
        },
        params,
    )
}

fn assistant_where(q: &AssistantQuery) -> (String, Vec<Value>) {
    let mut params: Vec<Value> = Vec::new();
    let mut w: Vec<String> = Vec::new();
    if let Some(m) = &q.metadata {
        params.push(m.clone());
        w.push(format!("data->'metadata' @> ${}::jsonb", params.len()));
    }
    if let Some(g) = &q.graph_id {
        params.push(Value::String(g.clone()));
        w.push(format!("data->>'graph_id' = ${}::text", params.len()));
    }
    if let Some(n) = &q.name {
        params.push(Value::String(n.to_lowercase()));
        w.push(format!(
            "position(${}::text in lower(data->>'name')) > 0",
            params.len()
        ));
    }
    if let Some(f) = &q.auth {
        w.push(auth_sql("(data->'metadata')", f, &mut params));
    }
    (
        if w.is_empty() {
            "true".into()
        } else {
            w.join(" AND ")
        },
        params,
    )
}

#[cfg(test)]
mod order_tests {
    use serde_json::{Map, Value, json};

    use crate::model::{Assistant, Cron, Run, RunStatus, Thread};

    fn keys(v: &Value) -> Vec<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }

    /// The field orders upstream's production image answers with on Postgres
    /// in captured reference responses.
    #[test]
    fn records_answer_in_the_field_order_of_upstreams_postgres_runtime() {
        let fresh = Thread::new("t".into(), Map::new());
        let mut thread = fresh.to_json();
        super::as_read(&mut thread);
        assert_eq!(
            keys(&thread),
            [
                "thread_id",
                "created_at",
                "updated_at",
                "state_updated_at",
                "metadata",
                "config",
                "error",
                "status",
                "values",
                "interrupts",
                "run_priority",
                "fairness_group"
            ]
        );
        assert_eq!(
            (&thread["error"], &thread["interrupts"]),
            (&Value::Null, &json!({}))
        );
        let mut t = fresh;
        t.has_run_fields = true;
        let mut thread = t.to_json();
        super::as_read(&mut thread);
        assert_eq!(
            keys(&thread),
            [
                "thread_id",
                "created_at",
                "updated_at",
                "state_updated_at",
                "metadata",
                "config",
                "error",
                "status",
                "values",
                "interrupts",
                "run_priority",
                "fairness_group"
            ]
        );

        let a = Assistant {
            assistant_id: "a".into(),
            graph_id: "g".into(),
            config: json!({"tags": ["t"], "recursion_limit": 5, "configurable": {"zz": 1}}),
            context: json!({}),
            metadata: Map::new(),
            name: "n".into(),
            description: None,
            created_at: "c".into(),
            updated_at: "u".into(),
            version: 1,
        };
        let mut assistant = a.to_json();
        super::as_read(&mut assistant);
        assert_eq!(
            keys(&assistant),
            [
                "assistant_id",
                "graph_id",
                "version",
                "created_at",
                "updated_at",
                "config",
                "context",
                "metadata",
                "name",
                "description"
            ]
        );
        assert_eq!(
            keys(&assistant["config"]),
            ["configurable", "tags", "recursion_limit"]
        );

        let kwargs = json!({"input": {}, "command": null, "config": {"tags": ["t"], "metadata": {}, "configurable": {}, "recursion_limit": 30}, "context": {},
            "stream_mode": ["values"], "interrupt_before": null, "interrupt_after": null, "webhook": null, "feedback_keys": null, "temporary": false,
            "subgraphs": false, "resumable": false, "checkpoint_during": true, "durability": "async"});
        let r = Run {
            run_id: "r".into(),
            thread_id: "t".into(),
            assistant_id: "a".into(),
            metadata: Map::new(),
            status: RunStatus::Success,
            kwargs,
            multitask_strategy: "reject".into(),
            created_at: "c".into(),
            updated_at: "u".into(),
            cancel_reason: Some("interrupt requested".into()),
            cancel_action: Some("interrupt".into()),
            attempt: 1,
            drains: 0,
            resume: false,
        };
        let mut run = r.to_json();
        super::as_read(&mut run);
        assert_eq!(
            keys(&run),
            [
                "run_id",
                "thread_id",
                "assistant_id",
                "created_at",
                "updated_at",
                "status",
                "metadata",
                "kwargs",
                "multitask_strategy",
                "langsmith_session_name",
                "cancel_reason",
                "priority"
            ]
        );
        assert_eq!(
            keys(&run["kwargs"]),
            [
                "input",
                "config",
                "context",
                "command",
                "stream_mode",
                "interrupt_before",
                "interrupt_after",
                "webhook",
                "feedback_keys",
                "temporary",
                "subgraphs",
                "resumable",
                "checkpoint_during",
                "durability"
            ]
        );
        assert_eq!(
            keys(&run["kwargs"]["config"]),
            ["configurable", "tags", "metadata", "recursion_limit"]
        );

        let payload = json!({"assistant_id": "a", "schedule": "0 0 1 1 *", "input": {}, "metadata": {}, "config": {"tags": ["t"], "configurable": {}},
            "interrupt_before": ["n"], "interrupt_after": "*", "multitask_strategy": "enqueue", "context": {}});
        let c = Cron {
            cron_id: "c".into(),
            assistant_id: "a".into(),
            thread_id: None,
            user_id: String::new(),
            end_time: None,
            schedule: "0 0 1 1 *".into(),
            timezone: None,
            payload: payload.as_object().unwrap().clone(),
            next_run_date: "n".into(),
            metadata: Map::new(),
            on_run_completed: Some("keep".into()),
            enabled: true,
            created_at: "c".into(),
            updated_at: "u".into(),
        };
        let mut cron = c.to_json();
        super::as_read(&mut cron);
        assert_eq!(
            keys(&cron),
            [
                "cron_id",
                "assistant_id",
                "thread_id",
                "on_run_completed",
                "end_time",
                "schedule",
                "timezone",
                "created_at",
                "updated_at",
                "user_id",
                "payload",
                "next_run_date",
                "metadata",
                "enabled"
            ]
        );
        assert_eq!(
            keys(&cron["payload"]),
            [
                "assistant_id",
                "input",
                "context",
                "metadata",
                "config",
                "interrupt_before",
                "interrupt_after",
                "multitask_strategy",
                "schedule"
            ]
        );
        assert_eq!(keys(&cron["payload"]["config"]), ["configurable", "tags"]);
    }

    /// Values as upstream's production image gives them back on Postgres, written and read alike
    /// in captured reference responses: the fields its core
    /// decodes with float64 numbers, the others as `jsonb` stores them.
    #[test]
    fn values_answer_as_upstreams_postgres_runtime_gives_them_back() {
        let v: Value = serde_json::from_str(r#"{"one": 1.0, "neg0": -0.0, "half": 0.5, "big": 12345678901234567890, "nul": "a\u0000b"}"#).unwrap();
        let mut md = v.as_object().unwrap().clone();
        md.insert("e\u{0}k".into(), json!(2.0));
        md.insert("max".into(), json!(u64::MAX));
        let r = Run {
            run_id: "r".into(),
            thread_id: "t".into(),
            assistant_id: "a".into(),
            metadata: md,
            status: RunStatus::Pending,
            kwargs: json!({"input": {"v": v}, "config": {"configurable": {"c": v}, "metadata": {"m": v}, "foo": v}, "context": v}),
            multitask_strategy: "reject".into(),
            created_at: "c".into(),
            updated_at: "u".into(),
            cancel_reason: None,
            cancel_action: None,
            attempt: 1,
            drains: 0,
            resume: false,
        };
        let mut run = r.to_json();
        super::as_read(&mut run);
        let text = |v: &Value| crate::jsonfmt::dumps(v);
        assert_eq!(
            text(&run["metadata"]),
            r#"{"big":12345678901234567000,"e�k":2,"half":0.5,"max":1.8446744073709552e+19,"neg0":0,"nul":"a�b","one":1}"#
        );
        assert_eq!(
            text(&run["kwargs"]["input"]),
            r#"{"v":{"big":12345678901234567890,"nul":"a�b","one":1.0,"half":0.5,"neg0":0.0}}"#
        );
        assert_eq!(
            text(&run["kwargs"]["context"]),
            r#"{"big":12345678901234567000,"nul":"a�b","one":1,"half":0.5,"neg0":0}"#
        );
        assert_eq!(
            text(&run["kwargs"]["config"]["configurable"]["c"]),
            text(&run["kwargs"]["context"])
        );
        assert_eq!(
            text(&run["kwargs"]["config"]["metadata"]["m"]),
            text(&run["kwargs"]["context"])
        );
        assert_eq!(
            text(&run["kwargs"]["config"]["foo"]),
            r#"{"big":12345678901234567890,"nul":"a�b","one":1.0,"half":0.5,"neg0":0.0}"#
        );
    }

    #[test]
    fn a_written_record_answers_in_the_order_a_read_of_it_gives() {
        let mut v = json!({"zeta": 0, "metadata": {"zz": {"y": 1, "b": 2}, "a": 1}, "payload": {"input": {"messages": [], "zz": 1}, "metadata": {"zeta": 1, "a": 2}}});
        super::as_read(&mut v);
        assert_eq!(
            serde_json::to_string(&v).unwrap(),
            r#"{"zeta":0,"metadata":{"a":1,"zz":{"b":2,"y":1}},"payload":{"input":{"zz":1,"messages":[]},"metadata":{"a":2,"zeta":1}}}"#
        );
    }
}

/// The queue paths of the split mode against a real Postgres (`LG_PG_URI`; skipped without it),
/// each test in a database of its own: taking expired runs in one statement (queue order, the
/// worker's own runs left out, every run to exactly one of concurrent takers), the claim marking
/// the thread `busy` in its commit, a run created with its thread `busy`, and a finished
/// attempt recorded with its thread only while the run is still the attempt's.
#[cfg(test)]
mod queue_tests {
    use super::*;
    use crate::model::{RunStatus, ThreadStatus};
    use serde_json::{Map, json};
    use std::sync::Arc;

    struct Db {
        database: String,
        schema: String,
        uri: String,
    }

    impl Db {
        async fn new() -> Option<Db> {
            let admin = std::env::var("LG_PG_URI").ok()?;
            static DATABASE: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
            let database = DATABASE
                .get_or_init(|| create_unless_another_process_did(&admin))
                .await
                .clone();
            let schema = format!("lgs_queue_{}", uuid::Uuid::new_v4().simple());
            let (c, conn) = tokio_postgres::connect(&database, tokio_postgres::NoTls)
                .await
                .unwrap();
            tokio::spawn(conn);
            c.batch_execute(&format!("CREATE SCHEMA {schema}"))
                .await
                .unwrap();
            let uri =
                format!("{database}?application_name={schema}&options=-c%20search_path%3D{schema}");
            Some(Db {
                database,
                schema,
                uri,
            })
        }
    }

    async fn create_unless_another_process_did(admin: &str) -> String {
        let (c, conn) = tokio_postgres::connect(admin, tokio_postgres::NoTls)
            .await
            .expect("LG_PG_URI");
        tokio::spawn(conn);
        if let Err(e) = c.batch_execute("CREATE DATABASE lgs_queue_tests").await {
            use tokio_postgres::error::SqlState;
            assert!(
                e.code().is_some_and(|c| [
                    SqlState::DUPLICATE_DATABASE,
                    SqlState::UNIQUE_VIOLATION
                ]
                .contains(c)),
                "{e}"
            );
        }
        format!("{}/lgs_queue_tests", admin.rsplit_once('/').unwrap().0)
    }

    impl Drop for Db {
        fn drop(&mut self) {
            let (database, schema) = (self.database.clone(), self.schema.clone());
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
                    let (c, conn) = tokio_postgres::connect(&database, tokio_postgres::NoTls).await.unwrap();
                    tokio::spawn(conn);
                    let _ = c.query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = $1", &[&schema]).await;
                    let _ = c.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await;
                })
            })
            .join()
            .unwrap();
        }
    }

    fn run(thread_id: &str) -> Run {
        Run {
            run_id: crate::model::new_id(),
            thread_id: thread_id.into(),
            assistant_id: "a".into(),
            metadata: Map::new(),
            status: RunStatus::Pending,
            kwargs: json!({}),
            multitask_strategy: "enqueue".into(),
            created_at: crate::model::now(),
            updated_at: crate::model::now(),
            cancel_reason: None,
            cancel_action: None,
            attempt: 1,
            drains: 0,
            resume: false,
        }
    }

    async fn thread(m: &PgMeta) -> String {
        let id = crate::model::new_id();
        m.thread_put(Thread::new(id.clone(), Map::new()))
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn take_expired_takes_in_queue_order_and_skips_own_runs() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 8).await.unwrap();
        let t = thread(&m).await;
        let rs: Vec<Run> = (0..4).map(|_| run(&t)).collect();
        for r in &rs {
            m.run_put(r.clone()).await.unwrap();
        }
        // a run owned by a live instance is not expired
        m.run_put_owned(run(&t), "other", 60.0).await.unwrap();
        let taken = m
            .take_expired("me", 30.0, std::slice::from_ref(&rs[1].run_id))
            .await
            .unwrap();
        let ids: Vec<&str> = taken.iter().map(|r| r.run_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                rs[0].run_id.as_str(),
                rs[2].run_id.as_str(),
                rs[3].run_id.as_str()
            ]
        );
        // taken: owned with a lease now, not taken again; the skipped one still is
        let again = m.take_expired("someone", 30.0, &[]).await.unwrap();
        assert_eq!(
            again.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
            [rs[1].run_id.as_str()]
        );
        assert!(
            m.take_expired("someone", 30.0, &[])
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn concurrent_takers_take_each_run_once() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = Arc::new(PgMeta::connect(&db.uri, 16).await.unwrap());
        let mut all = std::collections::BTreeSet::new();
        for _ in 0..40 {
            let t = thread(&m).await;
            let r = run(&t);
            all.insert(r.run_id.clone());
            m.run_put(r).await.unwrap();
        }
        let takers: Vec<_> = (0..4)
            .map(|i| {
                let m = m.clone();
                tokio::spawn(async move {
                    let mut got = Vec::new();
                    for _ in 0..5 {
                        got.extend(
                            m.take_expired(&format!("w{i}"), 30.0, &[])
                                .await
                                .unwrap()
                                .into_iter()
                                .map(|r| r.run_id),
                        );
                    }
                    got
                })
            })
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for t in takers {
            for id in t.await.unwrap() {
                assert!(seen.insert(id.clone()), "{id} taken twice");
            }
        }
        assert_eq!(seen, all);
    }

    #[tokio::test]
    async fn claim_marks_the_thread_busy() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let (first, second) = (run(&t), run(&t));
        m.run_put(first.clone()).await.unwrap();
        m.run_put(second.clone()).await.unwrap();
        // queued behind the first: busy, the thread untouched
        assert!(matches!(
            m.run_claim(&second, "me", 30.0).await.unwrap(),
            Claim::Busy
        ));
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Idle
        );
        let Claim::Claimed(r) = m.run_claim(&first, "me", 30.0).await.unwrap() else {
            panic!("not claimed")
        };
        assert_eq!(r.status, RunStatus::Running);
        assert_eq!(
            m.run_get(&first.run_id).await.unwrap().unwrap().status,
            RunStatus::Running
        );
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Busy
        );
        // claimed once
        assert!(matches!(
            m.run_claim(&first, "other", 30.0).await.unwrap(),
            Claim::Gone
        ));
    }

    #[tokio::test]
    async fn a_search_without_filters_reads_its_page_from_the_created_at_index() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        for _ in 0..1000 {
            thread(&m).await;
        }
        let c = m.acquire().await.unwrap();
        c.batch_execute("ANALYZE lgs_thread").await.unwrap();
        for desc in [true, false] {
            let q = ThreadQuery {
                metadata: None,
                values: None,
                status: None,
                ids: None,
                auth: None,
                sort_by: "created_at".into(),
                desc,
                limit: 10,
                offset: 0,
            };
            let plan: Vec<String> = c
                .query(&format!("EXPLAIN {}", thread_search_sql(&q).0), &[])
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert!(
                plan.iter().any(|l| l.contains("lgs_thread_created_idx")),
                "desc={desc}: {plan:#?}"
            );
        }
    }

    #[tokio::test]
    async fn an_ids_search_reads_its_threads_by_key() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        for _ in 0..1000 {
            thread(&m).await;
        }
        let c = m.acquire().await.unwrap();
        c.batch_execute("ANALYZE lgs_thread").await.unwrap();
        let q = ThreadQuery {
            metadata: None,
            values: None,
            status: None,
            ids: Some(vec!["nope".into()]),
            auth: None,
            sort_by: "created_at".into(),
            desc: true,
            limit: 10,
            offset: 0,
        };
        let (sql, params) = thread_search_sql(&q);
        let boxed = json_params(&sql, &params);
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = boxed
            .iter()
            .map(|b| b.as_ref() as &(dyn tokio_postgres::types::ToSql + Sync))
            .collect();
        let plan: Vec<String> = c
            .query(&format!("EXPLAIN {sql}"), &refs)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert!(
            plan.iter().any(|l| l.contains("lgs_thread_pkey")),
            "ids: {plan:#?}"
        );
    }

    #[tokio::test]
    async fn nul_is_stored_as_the_replacement_character_and_found_by_search() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let id = crate::model::new_id();
        let md = json!({"u": "a\u{0}b", "lit": "\\u0000", "k\u{0}ey": "v"});
        m.thread_put(Thread::new(id.clone(), md.as_object().unwrap().clone()))
            .await
            .unwrap();
        let stored = m.thread_get(&id).await.unwrap().unwrap().metadata;
        assert_eq!(
            Value::Object(stored),
            json!({"u": "a\u{fffd}b", "lit": "\\ufffd", "k\u{fffd}ey": "v"})
        );
        let auth = json!({"k\u{0}ey": {"$eq": "v"}, "u": "a\u{0}b"})
            .as_object()
            .cloned();
        let q = ThreadQuery {
            metadata: Some(json!({"k\u{0}ey": "v", "lit": "\\u0000"})),
            auth,
            limit: 10,
            ..Default::default()
        };
        assert_eq!(m.thread_search(&q).await.unwrap().0.len(), 1);
    }

    #[tokio::test]
    async fn a_run_keeps_its_created_at_where_an_older_binarys_claim_reads_it() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let (a, b) = (run(&t), run(&t));
        m.run_put(a.clone()).await.unwrap();
        m.run_insert_new(b.clone(), Some(("me", 30.0)))
            .await
            .unwrap();
        let Claim::Claimed(_) = m.run_claim(&a, "me", 30.0).await.unwrap() else {
            panic!("not claimed")
        };
        m.run_modify(&a.run_id, &mut |r: &mut Run| r.status = RunStatus::Success)
            .await
            .unwrap();
        let rows = m
            .rows(
                "SELECT run_id, data->>'created_at' FROM lgs_run ORDER BY seq",
                &[],
            )
            .await
            .unwrap();
        let got: Vec<(String, Option<String>)> =
            rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        assert_eq!(
            got,
            [
                (a.run_id, Some(a.created_at)),
                (b.run_id, Some(b.created_at))
            ]
        );
    }

    #[tokio::test]
    async fn a_lease_is_renewed_only_past_half_its_term() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let r = run(&t);
        m.run_insert_new(r.clone(), Some(("me", 60.0)))
            .await
            .unwrap();
        let left = async || -> f64 {
            let rows = m.rows("SELECT extract(epoch FROM lease_until - now())::float8 FROM lgs_run WHERE run_id = $1", &[&r.run_id]).await.unwrap();
            rows[0].get(0)
        };
        m.exec(
            "UPDATE lgs_run SET lease_until = now() + interval '40 seconds' WHERE run_id = $1",
            &[&r.run_id],
        )
        .await
        .unwrap();
        m.renew_leases("me", std::slice::from_ref(&r.run_id), 60.0)
            .await
            .unwrap();
        assert!(left().await < 41.0, "renewed before half its term");
        m.exec(
            "UPDATE lgs_run SET lease_until = now() + interval '20 seconds' WHERE run_id = $1",
            &[&r.run_id],
        )
        .await
        .unwrap();
        m.renew_leases("me", std::slice::from_ref(&r.run_id), 60.0)
            .await
            .unwrap();
        assert!(left().await > 55.0, "not renewed past half its term");
        m.renew_leases("other", std::slice::from_ref(&r.run_id), 600.0)
            .await
            .unwrap();
        assert!(left().await < 61.0, "renewed by another owner");
    }

    #[tokio::test]
    async fn a_stopping_owner_hands_its_pending_runs_over_and_keeps_its_running_ones() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let (running, queued) = (run(&t), run(&t));
        m.run_insert_new(running.clone(), Some(("me", 120.0)))
            .await
            .unwrap();
        m.run_insert_new(queued.clone(), Some(("me", 120.0)))
            .await
            .unwrap();
        let Claim::Claimed(_) = m.run_claim(&running, "me", 120.0).await.unwrap() else {
            panic!("not claimed")
        };
        m.release_pending("me").await.unwrap();
        let taken: Vec<String> = m
            .take_expired("other", 120.0, &[])
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect();
        assert_eq!(taken, [queued.run_id]);
    }

    #[tokio::test]
    async fn a_values_search_finds_threads_an_older_binary_wrote() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let mut new = Thread::new(crate::model::new_id(), Map::new());
        new.values = Some(json!({"k": "v"}));
        m.thread_put(new.clone()).await.unwrap();
        let mut old = Thread::new(crate::model::new_id(), Map::new());
        old.values = Some(json!({"k": "v"}));
        let mut slim = serde_json::to_value(&old).unwrap();
        slim.as_object_mut().unwrap().remove("values");
        m.exec(
            "INSERT INTO lgs_thread (thread_id, doc, data) VALUES ($1, $2::text::json, $3::text::jsonb)",
            &[&old.thread_id, &dumps(&old), &dumps(&slim)],
        )
        .await
        .unwrap();
        let q = ThreadQuery {
            values: Some(json!({"k": "v"})),
            limit: 10,
            ..Default::default()
        };
        let (found, more) = m.thread_search(&q).await.unwrap();
        let mut ids: Vec<&str> = found.iter().map(|t| t.thread_id.as_str()).collect();
        ids.sort();
        let mut want = [new.thread_id.as_str(), old.thread_id.as_str()];
        want.sort();
        assert_eq!((ids, more), (want.to_vec(), false));
        new.values = Some(json!({"k": "w"}));
        m.exec(
            "UPDATE lgs_thread SET doc = $2::text::json WHERE thread_id = $1",
            &[&new.thread_id, &dumps(&new)],
        )
        .await
        .unwrap();
        let (found, _) = m.thread_search(&q).await.unwrap();
        assert_eq!(
            found
                .iter()
                .map(|t| t.thread_id.as_str())
                .collect::<Vec<_>>(),
            [old.thread_id.as_str()]
        );
        assert_eq!(
            m.thread_get(&new.thread_id).await.unwrap().unwrap().values,
            Some(json!({"k": "w"}))
        );
    }

    #[tokio::test]
    async fn a_search_reads_the_newest_thread_first_and_reports_more_when_the_page_is_full() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let mut ids = Vec::new();
        for day in ["03", "01", "02"] {
            let mut t = Thread::new(crate::model::new_id(), Map::new());
            t.created_at = format!("2026-01-{day}T00:00:00.000000+00:00");
            m.thread_put(t.clone()).await.unwrap();
            ids.push(t.thread_id);
        }
        let search = |limit| ThreadQuery {
            status: Some("idle".into()),
            desc: true,
            limit,
            ..Default::default()
        };
        let (page, more) = m.thread_search(&search(2)).await.unwrap();
        assert_eq!(
            (
                page.iter().map(|t| t.thread_id.clone()).collect::<Vec<_>>(),
                more
            ),
            (vec![ids[0].clone(), ids[2].clone()], true)
        );
        assert!(m.thread_search(&search(3)).await.unwrap().1);
        assert!(!m.thread_search(&search(4)).await.unwrap().1);
    }

    #[tokio::test]
    async fn run_create_writes_the_run_and_its_thread_together() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let r = run(&t);
        let busy = |th: &mut Thread| th.status = ThreadStatus::Busy;
        assert!(
            m.run_create(r.clone(), None, true, &mut { busy })
                .await
                .unwrap()
        );
        assert_eq!(
            m.run_get(&r.run_id).await.unwrap().unwrap().status,
            RunStatus::Pending
        );
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Busy
        );
        // a taken id: nothing written (the thread left as it is)
        m.thread_modify(&t, &mut |th: &mut Thread| th.status = ThreadStatus::Idle)
            .await
            .unwrap();
        let mut dup = run(&t);
        dup.run_id = r.run_id.clone();
        dup.attempt = 7;
        assert!(!m.run_create(dup, None, true, &mut { busy }).await.unwrap());
        assert_eq!(m.run_get(&r.run_id).await.unwrap().unwrap().attempt, 1);
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Idle
        );
        // with an owner: leased to it (not expired)
        let owned = run(&t);
        assert!(
            m.run_create(owned.clone(), Some(("me", 30.0)), false, &mut { busy })
                .await
                .unwrap()
        );
        assert!(
            m.take_expired("other", 30.0, std::slice::from_ref(&r.run_id))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn run_finish_records_only_the_attempt_that_owns_the_run() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let m = PgMeta::connect(&db.uri, 4).await.unwrap();
        let t = thread(&m).await;
        let r = run(&t);
        m.run_put(r.clone()).await.unwrap();
        let mut ft = |th: &mut Thread| th.status = ThreadStatus::Error;
        let attempt = |a: u32| {
            move |x: &mut Run| {
                if x.attempt != a || !x.status.is_active() {
                    return false;
                }
                x.status = RunStatus::Success;
                true
            }
        };
        // another instance took the run over (attempt 2): attempt 1 writes nothing
        m.run_modify(&r.run_id, &mut |x: &mut Run| x.attempt = 2)
            .await
            .unwrap();
        assert!(
            m.run_finish(&t, &r.run_id, &mut ft, &mut attempt(1), false, None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Idle
        );
        assert_eq!(
            m.run_get(&r.run_id).await.unwrap().unwrap().status,
            RunStatus::Pending
        );
        // attempt 2 records both
        let done = m
            .run_finish(&t, &r.run_id, &mut ft, &mut attempt(2), false, None)
            .await
            .unwrap()
            .expect("recorded")
            .expect("the run");
        assert_eq!(done.status, RunStatus::Success);
        assert_eq!(
            m.run_get(&r.run_id).await.unwrap().unwrap().status,
            RunStatus::Success
        );
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Error
        );
        // a deleted run: the thread is still recorded
        m.run_delete(&r.run_id).await.unwrap();
        let mut idle = |th: &mut Thread| th.status = ThreadStatus::Idle;
        assert!(matches!(
            m.run_finish(&t, &r.run_id, &mut idle, &mut attempt(2), false, None)
                .await
                .unwrap(),
            Some(None)
        ));
        assert_eq!(
            m.thread_get(&t).await.unwrap().unwrap().status,
            ThreadStatus::Idle
        );
    }

    /// Option ② of D5: the records pool (the checkpointer's connections too) and the store share
    /// one budget (upstream's one pool of `LANGGRAPH_POSTGRES_POOL_MAX_SIZE`): under concurrent load on all three the
    /// database never sees more of the process's connections than the budget and every call
    /// succeeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn records_checkpointer_and_store_never_exceed_the_one_budget() {
        use quantum_agent::prelude::*;
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        const BUDGET: usize = 8;
        let budget = connection_budget(BUDGET);
        let wait = std::time::Duration::from_secs(15);
        let m = Arc::new(
            PgMeta::connect_budgeted(&db.uri, budget.clone(), wait)
                .await
                .unwrap(),
        );
        migrate_checkpointer(&db.uri, Some(budget.take(budget.id(), wait).await.unwrap()))
            .await
            .unwrap();
        let pg = quantum_agent_checkpoint_postgres::PgSaver::on_pool(m.saver_pool());
        let store = Arc::new(
            quantum_agent_checkpoint_postgres::PostgresStore::connect_budgeted(
                &db.uri,
                4,
                budget.clone(),
                wait,
                None,
                Default::default(),
                None,
            )
            .await
            .unwrap(),
        );
        store.setup(None).await.unwrap();
        let pg = Arc::new(pg);
        let saver = Saver::from_arc(pg.clone());

        // Postgres lists a backend in pg_stat_activity for a moment after its client closed it (the
        // permit already returned): a sample over the budget recounts once those had time to exit
        let (database, schema) = (db.database.clone(), db.schema.clone());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sampler = {
            let stop = stop.clone();
            tokio::spawn(async move {
                let (c, conn) = tokio_postgres::connect(&database, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                tokio::spawn(conn);
                let backends =
                    async |c: &tokio_postgres::Client| -> Vec<(i32, std::time::SystemTime)> {
                        let rows = c.query("SELECT pid, backend_start FROM pg_stat_activity WHERE application_name = $1", &[&schema]).await.unwrap();
                        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
                    };
                let mut peak = 0usize;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut seen = backends(&c).await;
                    if seen.len() > BUDGET {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let now = backends(&c).await;
                        seen.retain(|b| now.contains(b));
                    }
                    peak = peak.max(seen.len());
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
                peak
            })
        };

        let mut g = StateGraph::new([("n", Reducer::Add)]);
        for (a, b) in [("a", "b"), ("b", "c")] {
            g.add_node(
                a,
                node_fn(|_, _| async move { Ok(vec![("n".to_string(), CVal::json(json!([1])))]) }),
            )
            .unwrap();
            g.add_edge(a, b).unwrap();
        }
        g.add_node(
            "c",
            node_fn(|_, _| async move { Ok(vec![("n".to_string(), CVal::json(json!([1])))]) }),
        )
        .unwrap();
        g.add_edge(START, "a").unwrap();
        let g = Arc::new(g.compile(CompileOpts::default()).unwrap());
        let mut tasks = Vec::new();
        for i in 0..96 {
            let (g, saver, m, store) = (g.clone(), saver.clone(), m.clone(), store.clone());
            tasks.push(tokio::spawn(async move {
                let t = thread(&m).await;
                invoke(
                    &g,
                    &saver,
                    &t,
                    Input::Value(json!({"n": []})),
                    &RunOpts::default(),
                    &mut |_| {},
                )
                .await
                .unwrap();
                let s = get_state(&g, &saver, &t, None, false).await.unwrap();
                assert_eq!(
                    quantum_agent::stream::state_json(&s.values)["n"],
                    json!([1, 1, 1]),
                    "thread {t}"
                );
                let mut th = m.thread_get(&t).await.unwrap().unwrap();
                th.status = ThreadStatus::Idle;
                m.thread_put(th).await.unwrap();
                let ns = vec!["budget".to_string()];
                let put = quantum_agent::store::base::Op::Put {
                    namespace: ns.clone(),
                    key: format!("k{i}"),
                    value: Some(json!({"i": i}).as_object().unwrap().clone()),
                    index: Default::default(),
                    ttl: None,
                };
                store.batch(vec![put]).await.unwrap();
                let got = store
                    .batch(vec![quantum_agent::store::base::Op::Get {
                        namespace: ns,
                        key: format!("k{i}"),
                        refresh_ttl: false,
                    }])
                    .await
                    .unwrap();
                assert!(matches!(
                    &got[0],
                    quantum_agent::store::base::OpResult::Item(Some(_))
                ));
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let peak = sampler.await.unwrap();
        assert!(
            peak <= BUDGET,
            "{peak} connections open at once, budget {BUDGET}"
        );
        assert!(budget.open() <= BUDGET);
        eprintln!("peak {peak}, budget open {}", budget.open());
        assert!(peak >= 4, "the load used the budget ({peak})");
    }

    /// soak90-enc-d5d3-r2 (three runs left pending, a stream hung): run A's attempt fails on a
    /// transient database error and is requeued; run B, enqueued behind A on the same instance,
    /// takes the instance's lock of the thread while A's next attempt waits out its pause, and
    /// finds A ahead of it in the queue (`Busy`). B must not hold that lock while it waits for A:
    /// A's next attempt waits for the lock, so neither would ever run (nor any later run of the
    /// thread). Both finish.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_requeued_run_is_not_starved_by_the_run_queued_behind_it() {
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt;
        use quantum_agent::prelude::*;
        use tower::ServiceExt;
        // the production stack: Postgres and Redis (`REDIS_URI`, as the server reads it; a test
        // Redis — the deployment marker of an earlier run's database is cleared)
        let Some(redis_uri) = crate::cluster::redis_uri() else {
            return eprintln!("REDIS_URI not set: skipped");
        };
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        {
            let mut c = redis::Client::open(redis_uri.as_str())
                .unwrap()
                .get_multiplexed_async_connection()
                .await
                .unwrap();
            let prefix = std::env::var("REDIS_KEY_PREFIX").unwrap_or_default();
            let _: () = redis::cmd("DEL")
                .arg(format!("{prefix}lg:run:deployment"))
                .query_async(&mut c)
                .await
                .unwrap();
        }
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut g = StateGraph::new([("n", Reducer::Add)]);
        g.add_node(
            "a",
            node_fn(|_, _| async move {
                if CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    // long enough for the second run to be queued behind this one
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    return Err(quantum_agent::errors::fail(
                        "OperationalError",
                        "terminating connection due to administrator command (SQLSTATE 57P01)",
                    ));
                }
                Ok(vec![("n".to_string(), CVal::json(json!([1])))])
            }),
        )
        .unwrap();
        g.add_edge(START, "a").unwrap();
        let mut graphs = crate::GraphRegistry::new();
        graphs.register("g", Arc::new(g.compile(CompileOpts::default()).unwrap()));
        let app = crate::AppState::new(
            crate::ServerConfig::postgres(graphs, &db.uri, 4)
                .await
                .unwrap(),
        )
        .await;
        let r = crate::api::router(app.clone(), None);
        let call = |method: &'static str, uri: String, body: Value| {
            let r = r.clone();
            async move {
                let req = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                let b = r
                    .oneshot(req)
                    .await
                    .unwrap()
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes();
                if b.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice::<Value>(&b).unwrap()
                }
            }
        };
        let tid = call("POST", "/threads".into(), json!({})).await["thread_id"]
            .as_str()
            .unwrap()
            .to_string();
        let a = call(
            "POST",
            format!("/threads/{tid}/runs"),
            json!({"assistant_id": "g", "input": {"n": []}}),
        )
        .await;
        assert!(a["run_id"].is_string(), "{a}");
        let b = call(
            "POST",
            format!("/threads/{tid}/runs"),
            json!({"assistant_id": "g", "input": {"n": []}, "multitask_strategy": "enqueue"}),
        )
        .await;
        assert!(b["run_id"].is_string(), "{b}");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let runs = call("GET", format!("/threads/{tid}/runs"), json!({})).await;
            let st: Vec<String> = runs
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["status"].as_str().unwrap_or_default().to_string())
                .collect();
            if st.len() == 2 && st.iter().all(|s| s == "success") {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "runs stuck: {st:?}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(
            CALLS.load(std::sync::atomic::Ordering::SeqCst) >= 3,
            "the first run retried, the second ran"
        );
    }

    /// A records call that cannot get a connection in time (the budget held elsewhere, as when
    /// the database stalls and every connection hangs) fails with a transient error — retried,
    /// and a run's attempt requeued — not a permanent one (soak90-enc-d5d3: "timeout waiting for
    /// server" answered 500 and a taken-over run ended in error).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_connection_in_time_is_a_transient_error() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        assert!(is_transient(&tokio_postgres::Error::__private_api_timeout()));
        let budget = connection_budget(4);
        let m = PgMeta::connect_budgeted(
            &db.uri,
            budget.clone(),
            std::time::Duration::from_millis(200),
        )
        .await
        .unwrap();
        // the pool's one connection busy, every other permit held by another member
        let held = m.acquire().await.unwrap();
        let others: Vec<_> = std::iter::from_fn(|| budget.try_take()).collect();
        assert!(!others.is_empty());
        let e = m
            .thread_get("00000000-0000-0000-0000-000000000000")
            .await
            .expect_err("no connection to be had");
        assert!(e.transient, "not transient: {e:?}");
        drop((held, others));
        assert!(
            m.thread_get("00000000-0000-0000-0000-000000000000")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[derive(Default)]
    struct NothingIdle {
        asked: tokio::sync::Notify,
    }

    impl quantum_agent_checkpoint_postgres::budget::Reclaim for NothingIdle {
        fn reclaim_idle(&self, _: std::time::Duration) -> bool {
            self.asked.notify_one();
            false
        }
    }

    /// A records call that dials while the budget is spent, the records pool holding part of it:
    /// once a pooled connection is idle again the call gets the budget's permit from it (the pool
    /// closes the idle one), instead of waiting out the timeout.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_records_dial_under_a_spent_budget_gets_the_pools_idle_connection() {
        let Some(db) = Db::new().await else {
            return eprintln!("LG_PG_URI not set: skipped");
        };
        let budget = connection_budget(4);
        let m = Arc::new(
            PgMeta::connect_budgeted(&db.uri, budget.clone(), std::time::Duration::from_secs(10))
                .await
                .unwrap(),
        );
        let busy = (m.acquire().await.unwrap(), m.acquire().await.unwrap());
        let other = Arc::new(NothingIdle::default());
        let id = budget.id();
        budget.join(
            id,
            Arc::downgrade(
                &(other.clone() as Arc<dyn quantum_agent_checkpoint_postgres::budget::Reclaim>),
            ),
        );
        let held: Vec<_> = std::iter::from_fn(|| budget.try_take()).collect();
        assert_eq!(budget.open(), 4);
        let call = tokio::spawn({
            let m = m.clone();
            async move { m.thread_get("00000000-0000-0000-0000-000000000000").await }
        });
        other.asked.notified().await;
        drop(busy);
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), call)
            .await
            .expect("the call waited out the budget's timeout");
        assert!(got.unwrap().unwrap().is_none());
        assert_eq!(budget.open(), 4);
        drop(held);
    }

    async fn thread_id_indexes(uri: &str) -> Vec<String> {
        let (c, conn) = tokio_postgres::connect(uri, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        let rows = c.query("SELECT indexname::text FROM pg_indexes WHERE schemaname = current_schema() AND indexname LIKE 'checkpoint%thread_id_idx' ORDER BY 1", &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    }

    #[tokio::test]
    async fn the_checkpointers_thread_id_indexes_go_where_the_role_may_drop_them() {
        for owner in [true, false] {
            let Some(db) = Db::new().await else {
                return eprintln!("LG_PG_URI not set: skipped");
            };
            quantum_agent_checkpoint_postgres::PgSaver::connect(&db.uri, 1)
                .await
                .unwrap()
                .setup()
                .await
                .unwrap();
            assert_eq!(thread_id_indexes(&db.uri).await.len(), 3);
            let role = format!("lgs_rows_{}", uuid::Uuid::new_v4().simple());
            let uri = if owner {
                db.uri.clone()
            } else {
                let (c, conn) = tokio_postgres::connect(&db.uri, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                tokio::spawn(conn);
                let schema = &db.schema;
                c.batch_execute(&format!(
                    "CREATE ROLE {role} LOGIN PASSWORD 'rows'; GRANT CREATE, USAGE ON SCHEMA {schema} TO {role};
                     GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {schema} TO {role}"
                ))
                .await
                .unwrap();
                let (scheme, rest) = db.uri.split_once("://").unwrap();
                let host = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
                format!("{scheme}://{role}:rows@{host}")
            };
            let started = migrate_checkpointer(&uri, None).await;
            let left = thread_id_indexes(&db.uri).await.len();
            if !owner {
                drop(db);
                let (c, conn) = tokio_postgres::connect(
                    &std::env::var("LG_PG_URI").unwrap(),
                    tokio_postgres::NoTls,
                )
                .await
                .unwrap();
                tokio::spawn(conn);
                c.batch_execute(&format!("DROP ROLE IF EXISTS {role}"))
                    .await
                    .unwrap();
            }
            assert_eq!(started, Ok(()), "owner: {owner}");
            assert_eq!(left, if owner { 0 } else { 3 }, "owner: {owner}");
        }
    }
}
