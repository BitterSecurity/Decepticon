//! `PostgresSaver` stores checkpoints and writes in PostgreSQL tables compatible with
//! existing checkpoint records.
//!
//! - `put`: primitive channel values (None/str/int/float/bool) stay inline in the checkpoint
//!   JSONB; every other value of a channel in `new_versions` becomes a `checkpoint_blobs` row
//!   (msgpack). Blob inserts and the checkpoint upsert run in one statement (a CTE over
//!   `unnest`) and commit together.
//! - `put_writes`: one `checkpoint_writes` row per write; upsert when every write is a special
//!   channel, else insert-or-ignore. One multi-row statement per call (one commit), as above.
//! - `latest`: a checkpoint row and blobs joined on
//!   `channel_versions` + pending writes, one round trip).
//!
//! Versions are written as `"{n:032}.{fraction}"` strings.
//!
//! Saves (`put`, `put_writes`) made around the same time commit together, one statement over the
//! three tables. Batching uses the environment variables
//! `CHECKPOINT_BATCH_DELAY`, `CHECKPOINT_MAX_BATCH_SIZE`). The shallow saver does not batch.

use std::collections::HashMap;

#[path = "transcript.rs"]
mod transcript_projection;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use indexmap::IndexMap;
use postgres_array::Array;
use serde_json::{Map, Value, json};
use tokio_postgres::types::{ToSql, Type};

pub use crate::group::{DEFAULT_DELAY as DEFAULT_BATCH_DELAY, Window};
use quantum_agent_checkpoint::value::{CVal, Error, Version, fail};
#[cfg(not(feature = "tls"))]
use tokio_postgres::NoTls;
use tokio_postgres::{Client, Statement};

use quantum_agent_checkpoint::__private::value_of;
use quantum_agent_checkpoint::base::{
    Checkpoint, CheckpointConfig, CheckpointTuple, Ckpt, DeltaHistory, Loaded, PendingWrite,
    PruneStrategy, is_transient, special_idx,
};
use quantum_agent_checkpoint::serde::encrypted::Cipher;
use quantum_agent_checkpoint::serde::{Serde, Typed, b64};

const SELECT_SQL: &str = r#"
select
    thread_id,
    checkpoint,
    checkpoint_ns,
    checkpoint_id,
    parent_checkpoint_id,
    metadata,
    (
        select array_agg(array[bl.channel::bytea, bl.type::bytea, bl.blob])
        from jsonb_each_text(checkpoint -> 'channel_versions')
        inner join checkpoint_blobs bl
            on bl.thread_id = checkpoints.thread_id
            and bl.checkpoint_ns = checkpoints.checkpoint_ns
            and bl.channel = jsonb_each_text.key
            and bl.version = jsonb_each_text.value
    ) as channel_values,
    (
        select
        array_agg(array[cw.task_id::text::bytea, cw.channel::bytea, cw.type::bytea, cw.blob, convert_to(cw.task_path, 'UTF8'), cw.idx::text::bytea])
        from checkpoint_writes cw
        where cw.thread_id = checkpoints.thread_id
            and cw.checkpoint_ns = checkpoints.checkpoint_ns
            and cw.checkpoint_id = checkpoints.checkpoint_id
    ) as pending_writes
from checkpoints "#;

/// `get_delta_channel_history` in one statement: from the target (`$4`, else the namespace's
/// latest) up its parents while a channel of `$3` has no stored value yet, each ancestor as
/// [`SELECT_SQL`] would return it with only those channels' blobs and writes.
const DELTA_SQL: &str = r#"
with recursive walk (checkpoint_id, parent_checkpoint_id, depth, want, remaining) as (
    select checkpoint_id, parent_checkpoint_id, 0, null::text[], $3::text[]
    from checkpoints
    where thread_id = $1 and checkpoint_ns = $2 and checkpoint_id = coalesce(
        $4::text, (select max(checkpoint_id) from checkpoints where thread_id = $1 and checkpoint_ns = $2))
    union all
    select c.checkpoint_id, c.parent_checkpoint_id, w.depth + 1, w.remaining,
        array(
            select ch from unnest(w.remaining) as ch
            where not (c.checkpoint -> 'channel_values' ? ch or exists (
                select 1 from checkpoint_blobs bl
                where bl.thread_id = $1 and bl.checkpoint_ns = $2 and bl.channel = ch
                    and bl.version = c.checkpoint -> 'channel_versions' ->> ch and bl.type <> 'empty'))
        )
    from walk w
    join checkpoints c on c.thread_id = $1 and c.checkpoint_ns = $2 and c.checkpoint_id = w.parent_checkpoint_id
    where cardinality(w.remaining) > 0
)
select
    c.thread_id,
    c.checkpoint,
    c.checkpoint_ns,
    c.checkpoint_id,
    c.parent_checkpoint_id,
    c.metadata,
    (
        select array_agg(array[bl.channel::bytea, bl.type::bytea, bl.blob])
        from unnest(w.want) as ch
        inner join checkpoint_blobs bl
            on bl.thread_id = $1
            and bl.checkpoint_ns = $2
            and bl.channel = ch
            and bl.version = c.checkpoint -> 'channel_versions' ->> ch
    ) as channel_values,
    (
        select
        array_agg(array[cw.task_id::text::bytea, cw.channel::bytea, cw.type::bytea, cw.blob, convert_to(cw.task_path, 'UTF8'), cw.idx::text::bytea])
        from checkpoint_writes cw
        where cw.thread_id = $1
            and cw.checkpoint_ns = $2
            and cw.checkpoint_id = c.checkpoint_id
            and cw.channel = any(w.want)
    ) as pending_writes
from walk w
join checkpoints c on c.thread_id = $1 and c.checkpoint_ns = $2 and c.checkpoint_id = w.checkpoint_id
where w.depth > 0
order by w.depth"#;

const WHERE_LATEST: &str =
    "WHERE thread_id = $1 AND checkpoint_ns = $2 ORDER BY checkpoint_id DESC LIMIT 1";
const WHERE_ID: &str = "WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id = $3";
/// `list(filter=…, before=…, limit=…)` (`_search_where`: metadata containment, id before).
const WHERE_LIST: &str = "WHERE thread_id = $1 AND checkpoint_ns = $2
    AND ($3::text IS NULL OR checkpoint_id < $3) AND ($4::jsonb IS NULL OR metadata @> $4)
    ORDER BY checkpoint_id DESC LIMIT $5";

const PUT_SQL: &str = "WITH b AS (
    INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, version, type, blob)
    SELECT $1, $2, ch, ver, ty, bl FROM unnest($7::text[], $8::text[], $9::text[], $10::bytea[]) AS u(ch, ver, ty, bl)
    ON CONFLICT (thread_id, checkpoint_ns, channel, version) DO NOTHING
)
INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, checkpoint, metadata)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id)
    DO UPDATE SET
        checkpoint = EXCLUDED.checkpoint,
        metadata = EXCLUDED.metadata";

const WRITES_SELECT: &str = "INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
    SELECT $1, $2, $3, $4, $5, idx, ch, ty, bl FROM unnest($6::int[], $7::text[], $8::text[], $9::bytea[]) AS u(idx, ch, ty, bl)
    ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)";

/// A batch of saves ([`crate::group`]) in one statement, so one transaction: the blobs and
/// checkpoints of its puts, then the writes of its `put_writes` (upstream's ingestion batch: COPY
/// blobs, COPY checkpoints, the writes, one transaction). A write row says whether it upserts
/// (every write of that call special) or inserts-or-ignores, as [`WRITES_SELECT`].
const BATCH_SQL: &str = "WITH b AS (
    INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, version, type, blob)
    SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::bytea[])
    ON CONFLICT (thread_id, checkpoint_ns, channel, version) DO NOTHING
), c AS (
    INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, checkpoint, metadata)
    SELECT * FROM unnest($7::text[], $8::text[], $9::text[], $10::text[], $11::jsonb[], $12::jsonb[])
    ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id)
    DO UPDATE SET checkpoint = EXCLUDED.checkpoint, metadata = EXCLUDED.metadata
), w AS (
    INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
    SELECT t, n, c, k, p, i, ch, ty, bl
    FROM unnest($13::text[], $14::text[], $15::text[], $16::text[], $17::text[], $18::int[], $19::text[], $20::text[], $21::bytea[], $22::bool[])
        AS u(t, n, c, k, p, i, ch, ty, bl, up)
    WHERE NOT up
    ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id, task_id, idx) DO NOTHING
)
INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
SELECT t, n, c, k, p, i, ch, ty, bl
FROM unnest($13::text[], $14::text[], $15::text[], $16::text[], $17::text[], $18::int[], $19::text[], $20::text[], $21::bytea[], $22::bool[])
    AS u(t, n, c, k, p, i, ch, ty, bl, up)
WHERE up
ON CONFLICT (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)
DO UPDATE SET channel = EXCLUDED.channel, type = EXCLUDED.type, blob = EXCLUDED.blob";

/// One save of the full saver, owned so that it can wait in a batch.
pub(crate) enum Save {
    /// A checkpoint row and its blob rows (channel, version, type, blob).
    Put {
        thread: String,
        ns: String,
        id: String,
        parent: Option<String>,
        body: Value,
        meta: Value,
        blobs: Vec<(String, String, String, Vec<u8>)>,
    },
    /// A task's writes (idx, channel, type, blob); `upsert` when every one is special.
    Writes {
        thread: String,
        ns: String,
        ckpt: String,
        task: String,
        path: String,
        upsert: bool,
        rows: Vec<(i32, String, String, Vec<u8>)>,
    },
}

#[derive(Clone, Copy)]
enum Q {
    Select,
    SelectId,
    SelectList,
    Put,
    UpsertWrites,
    InsertWrites,
    Batch,
    Delta,
}

impl Q {
    const N: usize = 8;

    fn sql(self) -> std::borrow::Cow<'static, str> {
        match self {
            Q::Select => format!("{SELECT_SQL}{WHERE_LATEST}").into(),
            Q::SelectId => format!("{SELECT_SQL}{WHERE_ID}").into(),
            Q::SelectList => format!("{SELECT_SQL}{WHERE_LIST}").into(),
            Q::Put => PUT_SQL.into(),
            Q::UpsertWrites => format!("{WRITES_SELECT} DO UPDATE SET channel = EXCLUDED.channel, type = EXCLUDED.type, blob = EXCLUDED.blob").into(),
            Q::InsertWrites => format!("{WRITES_SELECT} DO NOTHING").into(),
            Q::Batch => BATCH_SQL.into(),
            Q::Delta => DELTA_SQL.into(),
        }
    }

    fn types(self) -> &'static [Type] {
        const T: Type = Type::TEXT;
        const TA: Type = Type::TEXT_ARRAY;
        match self {
            Q::Select => &[T, T],
            Q::SelectId => &[T, T, T],
            Q::SelectList => &[T, T, T, Type::JSONB, Type::INT8],
            Q::Put => &[
                T,
                T,
                T,
                T,
                Type::JSONB,
                Type::JSONB,
                TA,
                TA,
                TA,
                Type::BYTEA_ARRAY,
            ],
            Q::UpsertWrites | Q::InsertWrites => {
                &[T, T, T, T, T, Type::INT4_ARRAY, TA, TA, Type::BYTEA_ARRAY]
            }
            Q::Batch => &[
                TA,
                TA,
                TA,
                TA,
                TA,
                Type::BYTEA_ARRAY,
                TA,
                TA,
                TA,
                TA,
                Type::JSONB_ARRAY,
                Type::JSONB_ARRAY,
                TA,
                TA,
                TA,
                TA,
                TA,
                Type::INT4_ARRAY,
                TA,
                TA,
                Type::BYTEA_ARRAY,
                Type::BOOL_ARRAY,
            ],
            Q::Delta => &[T, T, TA, T],
        }
    }
}

/// Unprepared executions of a statement on a connection before it is prepared: psycopg's default
/// `prepare_threshold`.
const PREPARE_THRESHOLD: u32 = 5;

struct Conn {
    client: Client,
    stmts: [tokio::sync::OnceCell<Statement>; Q::N],
    calls: [std::sync::atomic::AtomicU32; Q::N],
}

/// One pool slot: its current connection, replaced when the server closed it (a restart), a
/// lock so that one caller redials while the others wait for it, and how many calls use it now.
struct Slot {
    cur: std::sync::RwLock<Arc<Conn>>,
    redial: tokio::sync::Mutex<()>,
    busy: AtomicUsize,
}

impl Slot {
    fn new(conn: Arc<Conn>) -> Arc<Self> {
        Arc::new(Slot {
            cur: std::sync::RwLock::new(conn),
            redial: tokio::sync::Mutex::new(()),
            busy: AtomicUsize::new(0),
        })
    }
}

/// A call's use of a slot (counted in [`Slot::busy`] until dropped).
struct InUse(Arc<Slot>);

impl Drop for InUse {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A connection pool the saver shares with other components (the server's records pool, as
/// upstream's server keeps its checkpointer on its one pool): one connection per call, back in the
/// pool when the call ends.
pub trait SharedPool: Send + Sync {
    fn get(
        &self,
    ) -> futures::future::BoxFuture<'_, Result<Box<dyn PooledConn>, tokio_postgres::Error>>;
}

/// A [`SharedPool`] connection, held for one call.
pub trait PooledConn: Send + Sync {
    fn client(&self) -> &Client;
    /// `sql` prepared on this connection, once per connection.
    fn prepare_cached<'a>(
        &'a self,
        sql: &'a str,
        types: &'a [Type],
    ) -> futures::future::BoxFuture<'a, Result<Statement, tokio_postgres::Error>>;
}

async fn dial(uri: &str) -> Result<Arc<Conn>, tokio_postgres::Error> {
    let (client, conn) = {
        #[cfg(feature = "tls")]
        {
            crate::tls::connect(uri).await
        }
        #[cfg(not(feature = "tls"))]
        {
            tokio_postgres::connect(uri, NoTls).await
        }
    }?;
    tokio::spawn(conn);
    Ok(Arc::new(Conn {
        client,
        stmts: Default::default(),
        calls: Default::default(),
    }))
}

/// A database error as the saver reports it: `CheckpointSaverError` with the SQLSTATE (when the
/// server sent one) in the message, which [`is_transient`] reads.
pub(crate) fn pg_fail(e: tokio_postgres::Error) -> Error {
    let closed = if e.is_closed() {
        " (connection closed)"
    } else {
        ""
    };
    fail(
        "CheckpointSaverError",
        format!("{}{closed}", pg_message(&e)),
    )
}

/// `db error: ERROR: <message> (SQLSTATE <code>)`: tokio-postgres's `Display` leaves out what the
/// server said.
fn pg_message(e: &tokio_postgres::Error) -> String {
    let state = e
        .code()
        .map(|c| format!(" (SQLSTATE {})", c.code()))
        .unwrap_or_default();
    match e.as_db_error() {
        Some(db) => format!("{e}: {db}{state}"),
        None => format!("{e}{state}"),
    }
}

enum PgRef {
    Own {
        conn: Arc<Conn>,
        _in_use: Option<InUse>,
    },
    Pooled(Box<dyn PooledConn>),
}

impl PgRef {
    fn client(&self) -> &Client {
        match self {
            PgRef::Own { conn, .. } => &conn.client,
            PgRef::Pooled(c) => c.client(),
        }
    }

    /// tokio-postgres's `prepare` is a round trip of its own (Parse/Describe/Sync), which Postgres
    /// counts as a commit.
    async fn query(
        &self,
        q: Q,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<tokio_postgres::Row>, tokio_postgres::Error> {
        let conn = match self {
            PgRef::Own { conn, .. } => conn,
            PgRef::Pooled(c) => {
                let st = c.prepare_cached(&q.sql(), q.types()).await?;
                return c.client().query(&st, params).await;
            }
        };
        let (client, i) = (&conn.client, q as usize);
        if let Some(st) = conn.stmts[i].get() {
            return client.query(st, params).await;
        }
        if conn.calls[i].fetch_add(1, Ordering::Relaxed) < PREPARE_THRESHOLD {
            let typed: Vec<(&(dyn ToSql + Sync), Type)> = params
                .iter()
                .copied()
                .zip(q.types().iter().cloned())
                .collect();
            return client.query_typed(&q.sql(), &typed).await;
        }
        let st = conn.stmts[i]
            .get_or_try_init(|| async { client.prepare_typed(&q.sql(), q.types()).await })
            .await?;
        client.query(st, params).await
    }

    async fn query_opt(
        &self,
        q: Q,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<tokio_postgres::Row>, tokio_postgres::Error> {
        Ok(self.query(q, params).await?.into_iter().next())
    }
}

/// `PostgresSaver.MIGRATIONS` (langgraph-checkpoint-postgres), applied by [`PgSaver::setup`] and
/// recorded in `checkpoint_migrations`.
pub const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS checkpoint_migrations (\n    v INTEGER PRIMARY KEY\n);",
    "CREATE TABLE IF NOT EXISTS checkpoints (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    checkpoint_id TEXT NOT NULL,\n    parent_checkpoint_id TEXT,\n    type TEXT,\n    checkpoint JSONB NOT NULL,\n    metadata JSONB NOT NULL DEFAULT '{}',\n    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id)\n);",
    "CREATE TABLE IF NOT EXISTS checkpoint_blobs (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    channel TEXT NOT NULL,\n    version TEXT NOT NULL,\n    type TEXT NOT NULL,\n    blob BYTEA,\n    PRIMARY KEY (thread_id, checkpoint_ns, channel, version)\n);",
    "CREATE TABLE IF NOT EXISTS checkpoint_writes (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    checkpoint_id TEXT NOT NULL,\n    task_id TEXT NOT NULL,\n    idx INTEGER NOT NULL,\n    channel TEXT NOT NULL,\n    type TEXT,\n    blob BYTEA NOT NULL,\n    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)\n);",
    "ALTER TABLE checkpoint_blobs ALTER COLUMN blob DROP not null;",
    "SELECT 1;",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoints_thread_id_idx ON checkpoints(thread_id);",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoint_blobs_thread_id_idx ON checkpoint_blobs(thread_id);",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoint_writes_thread_id_idx ON checkpoint_writes(thread_id);",
    "ALTER TABLE checkpoint_writes ADD COLUMN IF NOT EXISTS task_path TEXT NOT NULL DEFAULT '';",
];

/// `ShallowPostgresSaver.MIGRATIONS` (shallow.py), verbatim: one checkpoint row per
/// (thread, namespace), one blob row per channel.
pub const SHALLOW_MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS checkpoint_migrations (\n    v INTEGER PRIMARY KEY\n);",
    "CREATE TABLE IF NOT EXISTS checkpoints (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    type TEXT,\n    checkpoint JSONB NOT NULL,\n    metadata JSONB NOT NULL DEFAULT '{}',\n    PRIMARY KEY (thread_id, checkpoint_ns)\n);",
    "CREATE TABLE IF NOT EXISTS checkpoint_blobs (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    channel TEXT NOT NULL,\n    type TEXT NOT NULL,\n    blob BYTEA,\n    PRIMARY KEY (thread_id, checkpoint_ns, channel)\n);",
    "CREATE TABLE IF NOT EXISTS checkpoint_writes (\n    thread_id TEXT NOT NULL,\n    checkpoint_ns TEXT NOT NULL DEFAULT '',\n    checkpoint_id TEXT NOT NULL,\n    task_id TEXT NOT NULL,\n    idx INTEGER NOT NULL,\n    channel TEXT NOT NULL,\n    type TEXT,\n    blob BYTEA NOT NULL,\n    PRIMARY KEY (thread_id, checkpoint_ns, checkpoint_id, task_id, idx)\n);",
    "\n    CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoints_thread_id_idx ON checkpoints(thread_id);\n    ",
    "\n    CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoint_blobs_thread_id_idx ON checkpoint_blobs(thread_id);\n    ",
    "\n    CREATE INDEX CONCURRENTLY IF NOT EXISTS checkpoint_writes_thread_id_idx ON checkpoint_writes(thread_id);\n    ",
    "\n    ALTER TABLE checkpoint_writes ADD COLUMN IF NOT EXISTS task_path TEXT NOT NULL DEFAULT '';\n    ",
];

/// shallow.py `SELECT_SQL`: the blob join has no version (one blob per channel); pending writes
/// are those of `checkpoint->>'id'`; `pending_sends` are every `__pregel_tasks` write of the
/// thread/namespace.
const SHALLOW_SELECT_SQL: &str = r#"
select
    thread_id,
    checkpoint,
    checkpoint_ns,
    metadata,
    (
        select array_agg(array[bl.channel::bytea, bl.type::bytea, bl.blob])
        from jsonb_each_text(checkpoint -> 'channel_versions')
        inner join checkpoint_blobs bl
            on bl.thread_id = checkpoints.thread_id
            and bl.checkpoint_ns = checkpoints.checkpoint_ns
            and bl.channel = jsonb_each_text.key
    ) as channel_values,
    (
        select
        array_agg(array[cw.task_id::text::bytea, cw.channel::bytea, cw.type::bytea, cw.blob, convert_to(cw.task_path, 'UTF8'), cw.idx::text::bytea])
        from checkpoint_writes cw
        where cw.thread_id = checkpoints.thread_id
            and cw.checkpoint_ns = checkpoints.checkpoint_ns
            and cw.checkpoint_id = (checkpoint->>'id')
    ) as pending_writes,
    (
        select array_agg(array[cw.type::bytea, cw.blob] order by cw.task_path, cw.task_id, cw.idx)
        from checkpoint_writes cw
        where cw.thread_id = checkpoints.thread_id
            and cw.checkpoint_ns = checkpoints.checkpoint_ns
            and cw.channel = '__pregel_tasks'
    ) as pending_sends
from checkpoints "#;

/// shallow.py `put`, in one statement (upstream: one pipeline, one implicit transaction):
/// drop the writes of checkpoints other than this one and its parent, upsert one blob per
/// channel in `new_versions` (`UPSERT_CHECKPOINT_BLOBS_SQL`), upsert the checkpoint
/// (`UPSERT_CHECKPOINTS_SQL`).
///
/// One deviation: writes of checkpoints newer than this one (uuid6 ids sort by time) stay. A run
/// saves a step's writes before the background put of the step's checkpoint (and the puts before
/// it) lands; upstream's delete then drops them (an interrupt lost), a race upstream's loop
/// has too and the Rust engine hits every time.
const SHALLOW_PUT_SQL: &str = "WITH d AS (
    DELETE FROM checkpoint_writes
    WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id NOT IN ($3, $4) AND checkpoint_id < $3
), b AS (
    INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, type, blob)
    SELECT $1, $2, ch, ty, bl FROM unnest($7::text[], $8::text[], $9::bytea[]) AS u(ch, ty, bl)
    ON CONFLICT (thread_id, checkpoint_ns, channel) DO UPDATE SET
        type = EXCLUDED.type,
        blob = EXCLUDED.blob
)
INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint, metadata)
    VALUES ($1, $2, $5, $6)
    ON CONFLICT (thread_id, checkpoint_ns)
    DO UPDATE SET
        checkpoint = EXCLUDED.checkpoint,
        metadata = EXCLUDED.metadata";

/// How long a saver that could not open another connection waits before trying again.
const GROW_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

enum Conns {
    /// Its own ([`PgSaver::connect`]).
    Own(Own),
    /// A pool shared with other components ([`PgSaver::on_pool`]).
    Pooled(Arc<dyn SharedPool>),
}

struct Own {
    uri: String,
    slots: std::sync::RwLock<Vec<Arc<Slot>>>,
    /// At most this many connections ([`PgSaver::with_max_connections`]): a call that finds
    /// every connection busy opens another until then.
    max: usize,
    /// One connection opened at a time; after a failed open (the server's `max_connections`),
    /// none before this instant.
    grow: tokio::sync::Mutex<Option<std::time::Instant>>,
    next: AtomicUsize,
}

pub struct PgSaver {
    conns: Conns,
    pub(crate) serde: Serde,
    /// `ShallowPostgresSaver` tables and SQL (see [`PgSaver::connect_shallow`]).
    shallow: bool,
    /// Saves committed in batches ([`crate::group`]; not the shallow saver's).
    group: crate::group::Group<Save>,
    server_json: bool,
}

/// Upstream's Postgres runtime writes JSON with `json_dumpb`, which replaces `\u0000` in the
/// encoded text with `\ufffd`. On the value: in every string and key, NUL becomes U+FFFD and the
/// text `\u0000` becomes `\ufffd`.
fn replace_nul(v: &mut Value) {
    fn text(s: &str) -> Option<String> {
        (s.contains('\0') || s.contains("\\u0000"))
            .then(|| s.replace('\0', "\u{fffd}").replace("\\u0000", "\\ufffd"))
    }
    match v {
        Value::String(s) => {
            if let Some(t) = text(s) {
                *s = t;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(replace_nul),
        Value::Object(m) => {
            if m.keys().any(|k| text(k).is_some()) {
                *m = std::mem::take(m)
                    .into_iter()
                    .map(|(k, v)| (text(&k).unwrap_or(k), v))
                    .collect();
            }
            m.values_mut().for_each(replace_nul);
        }
        _ => {}
    }
}

fn is_primitive(v: &CVal) -> bool {
    matches!(v, CVal::One(x) if matches!(**x, Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)))
}

impl Own {
    /// A slot for one call, counted busy: a free one if any (from a rotating start), else a new
    /// one while below `max`, else the least busy.
    async fn take_slot(&self) -> Arc<Slot> {
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let free = |slots: &[Arc<Slot>]| {
            let n = slots.len();
            (0..n)
                .map(|k| &slots[(start + k) % n])
                .find(|s| {
                    s.busy
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                })
                .cloned()
        };
        let (found, n) = {
            let slots = self.slots.read().unwrap_or_else(|p| p.into_inner());
            (free(&slots), slots.len())
        };
        if let Some(s) = found {
            return s;
        }
        if n < self.max
            && let Ok(mut g) = self.grow.try_lock()
            && g.is_none_or(|t| std::time::Instant::now() >= t)
            && self.slots.read().unwrap_or_else(|p| p.into_inner()).len() < self.max
        {
            match dial(&self.uri).await {
                Ok(c) => {
                    let s = Slot::new(c);
                    s.busy.store(1, Ordering::Release);
                    self.slots
                        .write()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(s.clone());
                    return s;
                }
                // not again for a while: every call finding all connections busy would try
                Err(_) => *g = Some(std::time::Instant::now() + GROW_RETRY),
            }
        }
        let slots = self.slots.read().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = free(&slots) {
            return s;
        }
        let s = slots
            .iter()
            .min_by_key(|s| s.busy.load(Ordering::Relaxed))
            .cloned()
            .expect("a saver has a connection");
        s.busy.fetch_add(1, Ordering::AcqRel);
        s
    }

    /// The slot's connection; one the server closed (a restart) is redialed first, its statements
    /// prepared again on next use.
    async fn slot_conn(&self, s: &Slot) -> Result<Arc<Conn>, tokio_postgres::Error> {
        let cur = s.cur.read().unwrap_or_else(|p| p.into_inner()).clone();
        if !cur.client.is_closed() {
            return Ok(cur);
        }
        let _g = s.redial.lock().await;
        let cur = s.cur.read().unwrap_or_else(|p| p.into_inner()).clone();
        if !cur.client.is_closed() {
            return Ok(cur);
        }
        let fresh = dial(&self.uri).await?;
        *s.cur.write().unwrap_or_else(|p| p.into_inner()) = fresh.clone();
        Ok(fresh)
    }
}

impl PgSaver {
    /// `pool` connections opened now. A call takes one no other call uses; with every one in
    /// use it shares the least busy (a connection pipelines concurrent queries, but its server
    /// process runs them one after another — each write waiting for its commit's WAL flush),
    /// or, below [`PgSaver::with_max_connections`], opens another.
    pub async fn connect(uri: &str, pool: usize) -> Result<Self, tokio_postgres::Error> {
        let mut slots = Vec::with_capacity(pool);
        for _ in 0..pool.max(1) {
            slots.push(Slot::new(dial(uri).await?));
        }
        let own = Own {
            uri: uri.to_string(),
            max: slots.len(),
            slots: std::sync::RwLock::new(slots),
            grow: tokio::sync::Mutex::new(None),
            next: AtomicUsize::new(0),
        };
        Ok(Self::with_conns(Conns::Own(own)))
    }

    fn with_conns(conns: Conns) -> Self {
        PgSaver {
            conns,
            serde: Serde::default(),
            shallow: false,
            group: Self::group_from_env(),
            server_json: false,
        }
    }

    /// `ShallowPostgresSaver` / `AsyncShallowPostgresSaver` (shallow.py; deprecated upstream
    /// since 2.0.20, still shipped): its own tables (`setup()` applies [`SHALLOW_MIGRATIONS`]),
    /// one checkpoint per thread/namespace, no history. Not to share a database with the
    /// full saver: the table names are the same.
    pub async fn connect_shallow(uri: &str, pool: usize) -> Result<Self, tokio_postgres::Error> {
        let mut s = Self::connect(uri, pool).await?;
        s.shallow = true;
        Ok(s)
    }

    /// Connections taken from `pool` per call (upstream's server runs its checkpointer on the
    /// one pool its records and store use): the saver holds none between calls.
    pub fn on_pool(pool: Arc<dyn SharedPool>) -> Self {
        Self::with_conns(Conns::Pooled(pool))
    }

    /// The pool given to [`PgSaver::on_pool`], if the saver was made with one.
    pub fn shared_pool(&self) -> Option<&Arc<dyn SharedPool>> {
        match &self.conns {
            Conns::Pooled(p) => Some(p),
            Conns::Own(_) => None,
        }
    }

    pub fn is_shallow(&self) -> bool {
        self.shallow
    }

    fn group_from_env() -> crate::group::Group<Save> {
        let (delay, max, slots) = crate::group::from_env();
        crate::group::Group::new(delay, max, slots, Window::Shared)
    }

    /// Group commit of saves: the first save of a batch waits up to `delay`
    /// for others, a batch closes at `max` saves (`max` 1 saves each alone), at most `slots`
    /// batches commit at once. Default from `CHECKPOINT_BATCH_DELAY`, `CHECKPOINT_MAX_BATCH_SIZE`,
    /// `CHECKPOINT_BATCH_CONCURRENCY`.
    pub fn with_batching(mut self, delay: std::time::Duration, max: usize, slots: usize) -> Self {
        self.group = crate::group::Group::new(delay, max, slots, self.group.window);
        self
    }

    /// When a batch's first save waits for others ([`Window`]); `Shared` unless set.
    pub fn with_window(mut self, window: Window) -> Self {
        self.group.window = window;
        self
    }

    /// One save on its own (one statement, one commit).
    async fn save_one(&self, s: &Save) -> Result<(), Error> {
        let c = self.conn().await.map_err(pg_fail)?;
        match s {
            Save::Put {
                thread,
                ns,
                id,
                parent,
                body,
                meta,
                blobs,
            } => {
                let chans: Vec<&str> = blobs.iter().map(|r| r.0.as_str()).collect();
                let vers: Vec<&str> = blobs.iter().map(|r| r.1.as_str()).collect();
                let types: Vec<&str> = blobs.iter().map(|r| r.2.as_str()).collect();
                let data: Vec<&[u8]> = blobs.iter().map(|r| r.3.as_slice()).collect();
                let p: [&(dyn ToSql + Sync); 10] = [
                    thread, ns, id, parent, body, meta, &chans, &vers, &types, &data,
                ];
                c.query(Q::Put, &p).await.map(drop).map_err(pg_fail)
            }
            Save::Writes {
                thread,
                ns,
                ckpt,
                task,
                path,
                upsert,
                rows,
            } => {
                let q = if *upsert {
                    Q::UpsertWrites
                } else {
                    Q::InsertWrites
                };
                let idxs: Vec<i32> = rows.iter().map(|r| r.0).collect();
                let chans: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
                let types: Vec<&str> = rows.iter().map(|r| r.2.as_str()).collect();
                let data: Vec<&[u8]> = rows.iter().map(|r| r.3.as_slice()).collect();
                let p: [&(dyn ToSql + Sync); 9] =
                    [thread, ns, ckpt, task, path, &idxs, &chans, &types, &data];
                c.query(q, &p).await.map(drop).map_err(pg_fail)
            }
        }
    }

    /// A batch in one statement (one transaction). On a connection error every save gets that
    /// error (as upstream, whose batch fails as a whole; callers retry transient errors); on any
    /// other error (a row the batch proposes twice, a bad value) each save is retried alone, so
    /// that each caller gets its own result.
    async fn save_batch(&self, ops: &[Arc<Save>]) -> Vec<Result<(), Error>> {
        if ops.len() == 1 {
            return vec![self.save_one(&ops[0]).await];
        }
        let r = self.save_batch_stmt(ops).await;
        match r {
            Ok(()) => ops.iter().map(|_| Ok(())).collect(),
            Err(e) if is_transient(&e) => ops.iter().map(|_| Err(e.clone())).collect(),
            Err(_) => {
                let mut out = Vec::with_capacity(ops.len());
                for s in ops {
                    out.push(self.save_one(s).await);
                }
                out
            }
        }
    }

    async fn save_batch_stmt(&self, ops: &[Arc<Save>]) -> Result<(), Error> {
        let (mut b_t, mut b_n, mut b_c, mut b_v, mut b_ty, mut b_d): (
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<&[u8]>,
        ) = Default::default();
        let (mut c_t, mut c_n, mut c_i, mut c_p, mut c_b, mut c_m): (
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<Option<&str>>,
            Vec<&Value>,
            Vec<&Value>,
        ) = Default::default();
        let (mut w_t, mut w_n, mut w_c, mut w_k, mut w_p): (
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
            Vec<&str>,
        ) = Default::default();
        let (mut w_i, mut w_ch, mut w_ty, mut w_d, mut w_up): (
            Vec<i32>,
            Vec<&str>,
            Vec<&str>,
            Vec<&[u8]>,
            Vec<bool>,
        ) = Default::default();
        for s in ops {
            match &**s {
                Save::Put {
                    thread,
                    ns,
                    id,
                    parent,
                    body,
                    meta,
                    blobs,
                } => {
                    for (ch, ver, ty, d) in blobs {
                        b_t.push(thread);
                        b_n.push(ns);
                        b_c.push(ch);
                        b_v.push(ver);
                        b_ty.push(ty);
                        b_d.push(d);
                    }
                    c_t.push(thread);
                    c_n.push(ns);
                    c_i.push(id);
                    c_p.push(parent.as_deref());
                    c_b.push(body);
                    c_m.push(meta);
                }
                Save::Writes {
                    thread,
                    ns,
                    ckpt,
                    task,
                    path,
                    upsert,
                    rows,
                } => {
                    for (i, ch, ty, d) in rows {
                        w_t.push(thread);
                        w_n.push(ns);
                        w_c.push(ckpt);
                        w_k.push(task);
                        w_p.push(path);
                        w_i.push(*i);
                        w_ch.push(ch);
                        w_ty.push(ty);
                        w_d.push(d);
                        w_up.push(*upsert);
                    }
                }
            }
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let p: [&(dyn ToSql + Sync); 22] = [
            &b_t, &b_n, &b_c, &b_v, &b_ty, &b_d, &c_t, &c_n, &c_i, &c_p, &c_b, &c_m, &w_t, &w_n,
            &w_c, &w_k, &w_p, &w_i, &w_ch, &w_ty, &w_d, &w_up,
        ];
        c.query(Q::Batch, &p).await.map(drop).map_err(pg_fail)
    }

    /// A save, committed with the saves made around the same time ([`crate::group`]); returns
    /// once it is committed.
    fn save(&self, mut s: Save) -> impl std::future::Future<Output = Result<(), Error>> + '_ {
        if self.server_json
            && let Save::Put { body, meta, .. } = &mut s
        {
            replace_nul(body);
            replace_nul(meta);
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            match &s {
                Save::Put { thread, .. } | Save::Writes { thread, .. } => thread.hash(&mut h),
            }
            h.finish()
        };
        self.group.submit(
            key,
            s,
            move |ops| async move { self.save_batch(&ops).await },
            move |op| async move { self.save_one(&op).await },
        )
    }

    /// Open more connections on demand, up to `max` in all (never fewer than those opened at
    /// [`PgSaver::connect`]): concurrent runs' saves then commit side by side (their WAL flushes
    /// grouped) instead of queueing behind each other on a few connections — upstream's
    /// checkpointer takes a connection of its pool (`LANGGRAPH_POSTGRES_POOL_MAX_SIZE`) per call.
    /// A connection that cannot be opened (the server's `max_connections`) is not an error: the
    /// call shares a busy one.
    pub fn with_max_connections(mut self, max: usize) -> Self {
        if let Conns::Own(o) = &mut self.conns {
            o.max = max.max(o.slots.read().unwrap_or_else(|p| p.into_inner()).len());
        }
        self
    }

    /// Connections the saver keeps open; 0 on a shared pool ([`PgSaver::on_pool`]).
    pub fn connections(&self) -> usize {
        match &self.conns {
            Conns::Own(o) => o.slots.read().unwrap_or_else(|p| p.into_inner()).len(),
            Conns::Pooled(_) => 0,
        }
    }

    async fn conn(&self) -> Result<PgRef, tokio_postgres::Error> {
        match &self.conns {
            Conns::Own(o) => {
                let in_use = InUse(o.take_slot().await);
                let conn = o.slot_conn(&in_use.0).await?;
                Ok(PgRef::Own {
                    conn,
                    _in_use: Some(in_use),
                })
            }
            Conns::Pooled(p) => Ok(PgRef::Pooled(p.get().await?)),
        }
    }

    /// The first connection, without counting it in use: the shallow saver's one connection,
    /// without prepared statements (the shallow tables lack the columns the full saver's
    /// statements name). One connection, as upstream's (one connection under a lock): statements
    /// run in the order sent, so a put's delete of older writes never overtakes a later
    /// checkpoint's writes. On a shared pool, a connection from it.
    async fn first(&self) -> Result<PgRef, tokio_postgres::Error> {
        match &self.conns {
            Conns::Own(o) => {
                let s = o.slots.read().unwrap_or_else(|p| p.into_inner())[0].clone();
                Ok(PgRef::Own {
                    conn: o.slot_conn(&s).await?,
                    _in_use: None,
                })
            }
            Conns::Pooled(p) => Ok(PgRef::Pooled(p.get().await?)),
        }
    }

    /// Write checkpoints and their metadata as upstream's server runtime does (`json_dumpb`: NUL
    /// in any string or key reads back as U+FFFD, the text `\u0000` as `\ufffd`); the library's
    /// `PostgresSaver` writes psycopg's default JSON, and a NUL in it fails the write. Metadata
    /// filters are bound as they are.
    pub fn with_server_json(mut self) -> Self {
        self.server_json = true;
        self
    }

    /// Encrypt blobs and writes (`PostgresSaver(conn, serde=EncryptedSerializer(…))`).
    pub fn with_cipher(mut self, cipher: std::sync::Arc<dyn Cipher>) -> Self {
        self.serde = Serde {
            cipher: Some(cipher),
        };
        self
    }

    fn typed(&self, channel: &str, v: &CVal) -> (String, Vec<u8>) {
        let t = match v {
            CVal::One(x) if x.is_null() => Typed::new("null", Vec::new()),
            other => self.serde.dump(channel, other),
        };
        (t.kind.into_owned(), t.data)
    }

    /// A stored value for the engine (`Serde::load`), read from the row's bytes: copied only
    /// when encrypted (decrypted in that copy), decoded in place otherwise.
    fn untyped(&self, t: &[u8], b: Option<&[u8]>) -> Option<Value> {
        let data = b.unwrap_or_default();
        match t {
            b"empty" => None,
            _ => {
                let kind = String::from_utf8_lossy(t);
                Some(if self.serde.cipher.is_some() && kind.contains('+') {
                    self.serde
                        .open_owned(Typed::new(kind.into_owned(), data.to_vec()))
                        .to_value()
                } else {
                    value_of(&kind, data)
                })
            }
        }
    }

    /// `setup()`: apply upstream's migrations (`checkpoint_migrations` records the applied
    /// versions; each runs once). Statements prepared before stay valid (tables only gain).
    pub async fn setup(&self) -> Result<(), tokio_postgres::Error> {
        let c0 = self.first().await?;
        let c = c0.client();
        let migrations = if self.shallow {
            SHALLOW_MIGRATIONS
        } else {
            MIGRATIONS
        };
        c.batch_execute(migrations[0]).await?;
        let version: i32 = c
            .query_opt(
                "SELECT v FROM checkpoint_migrations ORDER BY v DESC LIMIT 1",
                &[],
            )
            .await?
            .map(|r| r.get(0))
            .unwrap_or(-1);
        for (v, sql) in migrations
            .iter()
            .enumerate()
            .skip((version + 1).max(0) as usize)
        {
            c.batch_execute(sql).await?;
            c.execute(
                "INSERT INTO checkpoint_migrations (v) VALUES ($1)",
                &[&(v as i32)],
            )
            .await?;
        }
        Ok(())
    }

    pub async fn truncate(&self) -> Result<(), tokio_postgres::Error> {
        self.first()
            .await?
            .client()
            .batch_execute("TRUNCATE checkpoints, checkpoint_blobs, checkpoint_writes")
            .await
    }

    /// (committed transactions, WAL bytes) of the database so far. Commit counts come from the
    /// statistics system, which backends flush when idle (at most every second), so callers read
    /// them after a pause.
    pub async fn io_counters(&self) -> (i64, i64) {
        let r = self
            .first()
            .await
            .expect("connect")
            .client()
            .query_one(
                "select xact_commit::bigint, (pg_current_wal_lsn() - '0/0'::pg_lsn)::bigint from pg_stat_database where datname = current_database()",
                &[],
            )
            .await
            .expect("io counters");
        (r.get(0), r.get(1))
    }

    /// Rows and bytes in the three tables, and their on-disk size.
    pub async fn stats(&self) -> Value {
        let r = self
            .first()
            .await
            .expect("connect")
            .client()
            .query_one(
                "select (select count(*) from checkpoints), (select count(*) from checkpoint_blobs), (select count(*) from checkpoint_writes),
                 (select coalesce(sum(octet_length(checkpoint::text) + octet_length(metadata::text)), 0) from checkpoints)::bigint,
                 (select coalesce(sum(octet_length(blob)), 0) from checkpoint_blobs)::bigint,
                 (select coalesce(sum(octet_length(blob)), 0) from checkpoint_writes)::bigint,
                 (pg_total_relation_size('checkpoints') + pg_total_relation_size('checkpoint_blobs') + pg_total_relation_size('checkpoint_writes'))::bigint",
                &[],
            )
            .await
            .expect("stats");
        json!({
            "rows": [r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2)],
            "bytes": [r.get::<_, i64>(3), r.get::<_, i64>(4), r.get::<_, i64>(5)],
            "relation_bytes": r.get::<_, i64>(6),
        })
    }

    pub(crate) async fn put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error> {
        if self.shallow {
            return self
                .shallow_put(thread, ns, ck, meta, values, new_versions, parent)
                .await;
        }
        let mut inline = Map::new();
        let mut blob_values: HashMap<&str, &CVal> = HashMap::new();
        for (k, v) in values {
            if is_primitive(v) {
                inline.insert(k.clone(), v.to_value());
            } else {
                blob_values.insert(k, v);
            }
        }
        let versions: Map<String, Value> = ck.versions_json();
        let seen: Map<String, Value> = ck.seen_json();
        let body = json!({
            "v": 4, "ts": ck.ts.text(), "id": ck.id, "channel_values": inline, "channel_versions": versions,
            "versions_seen": seen, "updated_channels": ck.updated,
        });
        let blobs: Vec<(String, String, String, Vec<u8>)> = new_versions
            .iter()
            .filter_map(|(k, ver)| {
                blob_values
                    .get(k.as_str())
                    .map(|v| (k.clone(), ver_text(&ck.ver_json(*ver)), self.typed(k, v)))
            })
            .map(|(k, ver, (t, b))| (k, ver, t, b))
            .collect();
        self.save(Save::Put {
            thread: thread.into(),
            ns: ns.into(),
            id: ck.id.clone(),
            parent: parent.map(Into::into),
            body,
            meta: meta.clone(),
            blobs,
        })
        .await
    }

    pub(crate) async fn put_writes(
        &self,
        thread: &str,
        ns: &str,
        ckpt_id: &str,
        task_id: &str,
        writes: &[(String, CVal)],
        task_path: &str,
    ) -> Result<(), Error> {
        let all_special = writes.iter().all(|(c, _)| special_idx(c).is_some());
        let rows: Vec<(i32, &String, String, Vec<u8>)> = writes
            .iter()
            .enumerate()
            .map(|(i, (ch, v))| {
                let (t, b) = self.typed(ch, v);
                (special_idx(ch).unwrap_or(i as i64) as i32, ch, t, b)
            })
            .collect();
        if self.shallow {
            let r: Vec<(i32, &str, &str, &[u8])> = rows
                .iter()
                .map(|r| (r.0, r.1.as_str(), r.2.as_str(), r.3.as_slice()))
                .collect();
            return Box::pin(self.shallow_put_writes_rows(
                thread,
                ns,
                ckpt_id,
                task_id,
                task_path,
                &r,
                all_special,
            ))
            .await
            .map_err(pg_fail);
        }
        let rows = rows
            .into_iter()
            .map(|(i, ch, t, b)| (i, ch.clone(), t, b))
            .collect();
        self.save(Save::Writes {
            thread: thread.into(),
            ns: ns.into(),
            ckpt: ckpt_id.into(),
            task: task_id.into(),
            path: task_path.into(),
            upsert: all_special,
            rows,
        })
        .await
    }

    pub(crate) async fn latest(&self, thread: &str, ns: &str) -> Result<Option<Loaded>, Error> {
        if self.shallow {
            return Ok(self
                .shallow_row(thread, ns)
                .await?
                .map(|r| self.shallow_loaded(&r)));
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let row = c
            .query_opt(Q::Select, &[&thread, &ns])
            .await
            .map_err(pg_fail)?;
        Ok(row.map(|row| self.row(&row)))
    }

    pub(crate) async fn get(
        &self,
        thread: &str,
        ns: &str,
        id: &str,
    ) -> Result<Option<Loaded>, Error> {
        if self.shallow {
            return self.latest(thread, ns).await;
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let row = c
            .query_opt(Q::SelectId, &[&thread, &ns, &id])
            .await
            .map_err(pg_fail)?;
        Ok(row.map(|row| self.row(&row)))
    }

    pub(crate) async fn list(
        &self,
        thread: &str,
        ns: &str,
        filter: Option<&Map<String, Value>>,
        before: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<Loaded>, Error> {
        if self.shallow {
            let cfg = CheckpointConfig::new(thread, ns, None);
            let before = before.map(|b| CheckpointConfig::new(thread, ns, Some(b)));
            return Ok(self
                .shallow_rows(Some(&cfg), filter, before.as_ref(), limit)
                .await?
                .iter()
                .map(|r| self.shallow_loaded(r))
                .collect());
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let filter: Option<Value> = filter.map(|f| Value::Object(f.clone()));
        let limit: Option<i64> = limit.map(|n| n as i64);
        let rows = c
            .query(Q::SelectList, &[&thread, &ns, &before, &filter, &limit])
            .await
            .map_err(pg_fail)?;
        Ok(rows.iter().map(|r| self.row(r)).collect())
    }

    fn row(&self, row: &tokio_postgres::Row) -> Loaded {
        let body: Value = row.get("checkpoint");
        let meta: Value = row.get("metadata");
        let mut values: IndexMap<String, Value> = IndexMap::new();
        if let Some(Value::Object(inline)) = body.get("channel_values") {
            for (k, v) in inline {
                values.insert(k.clone(), v.clone());
            }
        }
        let blobs: Option<Array<Option<&[u8]>>> = row.get("channel_values");
        if let Some(a) = blobs {
            let flat: Vec<&Option<&[u8]>> = a.iter().collect();
            for t in flat.chunks(3) {
                let name = String::from_utf8_lossy(t[0].as_deref().unwrap_or_default()).to_string();
                if let Some(v) = self.untyped(t[1].as_deref().unwrap_or_default(), t[2].as_deref())
                {
                    values.insert(name, v);
                }
            }
        }
        let writes: Option<Array<Option<&[u8]>>> = row.get("pending_writes");
        let mut pending: Vec<(String, String, i64, String, Value)> = Vec::new();
        if let Some(a) = writes {
            let flat: Vec<&Option<&[u8]>> = a.iter().collect();
            for w in flat.chunks(6) {
                let s = |i: usize| {
                    String::from_utf8_lossy(w[i].as_deref().unwrap_or_default()).to_string()
                };
                let v = self
                    .untyped(w[2].as_deref().unwrap_or_default(), w[3].as_deref())
                    .unwrap_or(Value::Null);
                pending.push((s(4), s(0), s(5).parse().unwrap_or(0), s(1), v));
            }
        }
        pending.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
        let id = body["id"].as_str().unwrap_or_default().to_string();
        Loaded {
            parent: row.get("parent_checkpoint_id"),
            ckpt: Ckpt::from_stored(
                id,
                body["ts"].as_str().unwrap_or_default().to_string(),
                body.get("channel_versions"),
                body.get("versions_seen"),
                body.get("updated_channels")
                    .and_then(|u| serde_json::from_value(u.clone()).ok()),
            ),
            meta,
            values,
            pending: pending
                .into_iter()
                .map(|(_, t, _, c, v)| (t, c, v))
                .collect(),
        }
    }

    // ---- public face

    fn typed_of(kind: &[u8], data: Option<&[u8]>) -> Typed {
        Typed::new(
            String::from_utf8_lossy(kind).into_owned(),
            data.unwrap_or_default().to_vec(),
        )
    }

    /// A row as a `CheckpointTuple`: inline primitives become msgpack values ("null" for None).
    fn tuple_row(row: &tokio_postgres::Row) -> CheckpointTuple {
        let thread: String = row.get("thread_id");
        let ns: String = row.get("checkpoint_ns");
        let id: String = row.get("checkpoint_id");
        let parent: Option<String> = row.get("parent_checkpoint_id");
        let mut body: Value = row.get("checkpoint");
        let meta: Value = row.get("metadata");
        let obj = body.as_object_mut().map(std::mem::take).unwrap_or_default();
        let mut cp = Checkpoint {
            id: id.clone(),
            ..Default::default()
        };
        let mut values: IndexMap<String, Typed> = IndexMap::new();
        for (k, v) in obj {
            match k.as_str() {
                "v" => cp.v = v.as_i64().unwrap_or(1),
                "id" => cp.id = v.as_str().unwrap_or(&id).to_string(),
                "ts" => cp.ts = v.as_str().unwrap_or_default().to_string(),
                "channel_values" => {
                    for (ck, cv) in v.as_object().cloned().unwrap_or_default() {
                        values.insert(
                            ck,
                            if cv.is_null() {
                                Typed::new("null", Vec::new())
                            } else {
                                Typed::msgpack(&cv)
                            },
                        );
                    }
                }
                "channel_versions" => {
                    cp.channel_versions = v
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .collect()
                }
                "versions_seen" => {
                    cp.versions_seen = v
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(n, s)| {
                            (
                                n,
                                s.as_object()
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .collect(),
                            )
                        })
                        .collect()
                }
                "updated_channels" => cp.updated_channels = serde_json::from_value(v).ok(),
                _ => {
                    cp.extra.insert(k, v);
                }
            }
        }
        let blobs: Option<Array<Option<&[u8]>>> = row.get("channel_values");
        if let Some(a) = blobs {
            let flat: Vec<&Option<&[u8]>> = a.iter().collect();
            for t in flat.chunks(3) {
                let name = String::from_utf8_lossy(t[0].as_deref().unwrap_or_default()).to_string();
                let typed = Self::typed_of(t[1].as_deref().unwrap_or_default(), t[2].as_deref());
                if !typed.is_empty_marker() {
                    values.insert(name, typed);
                }
            }
        }
        cp.channel_values = values;
        let writes: Option<Array<Option<&[u8]>>> = row.get("pending_writes");
        let mut pending: Vec<(String, String, i64, PendingWrite)> = Vec::new();
        if let Some(a) = writes {
            let flat: Vec<&Option<&[u8]>> = a.iter().collect();
            for w in flat.chunks(6) {
                let s = |i: usize| {
                    String::from_utf8_lossy(w[i].as_deref().unwrap_or_default()).to_string()
                };
                let pw = PendingWrite {
                    task_id: s(0),
                    channel: s(1),
                    value: Self::typed_of(w[2].as_deref().unwrap_or_default(), w[3].as_deref()),
                };
                pending.push((s(4), s(0), s(5).parse().unwrap_or(0), pw));
            }
        }
        pending.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
        CheckpointTuple {
            config: CheckpointConfig::new(&thread, &ns, Some(&id)),
            checkpoint: cp,
            metadata: meta,
            parent_config: parent
                .as_deref()
                .map(|p| CheckpointConfig::new(&thread, &ns, Some(p))),
            pending_writes: pending.into_iter().map(|p| p.3).collect(),
        }
    }

    pub(crate) async fn get_tuple(
        &self,
        config: &CheckpointConfig,
    ) -> Result<Option<CheckpointTuple>, Error> {
        if self.shallow {
            return Ok(self
                .shallow_row(&config.thread_id, &config.checkpoint_ns)
                .await?
                .map(|r| Self::shallow_tuple(&r)));
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let (t, ns) = (&config.thread_id, &config.checkpoint_ns);
        let row = match &config.checkpoint_id {
            Some(id) => c.query_opt(Q::SelectId, &[t, ns, id]).await,
            None => c.query_opt(Q::Select, &[t, ns]).await,
        }
        .map_err(pg_fail)?;
        Ok(row.map(|row| Self::tuple_row(&row)))
    }

    pub(crate) async fn list_tuples(
        &self,
        config: Option<&CheckpointConfig>,
        filter: Option<&Map<String, Value>>,
        before: Option<&CheckpointConfig>,
        limit: Option<usize>,
    ) -> Result<Vec<CheckpointTuple>, Error> {
        if self.shallow {
            return Ok(self
                .shallow_rows(config, filter, before, limit)
                .await?
                .iter()
                .map(Self::shallow_tuple)
                .collect());
        }
        // `_search_where`; the SQL changes per call, so its parameters are typed and it is parsed,
        // bound and run in one round trip (`query_typed`) instead of a separate prepare
        let mut wheres: Vec<String> = Vec::new();
        let mut params: Vec<(Box<dyn ToSql + Sync + Send>, Type)> = Vec::new();
        let mut arg =
            |w: &str, p: Box<dyn ToSql + Sync + Send>, ty: Type, wheres: &mut Vec<String>| {
                params.push((p, ty));
                wheres.push(w.replace("$?", &format!("${}", params.len())));
            };
        if let Some(c) = config {
            arg(
                "thread_id = $?",
                Box::new(c.thread_id.clone()),
                Type::TEXT,
                &mut wheres,
            );
            if !c.any_ns {
                arg(
                    "checkpoint_ns = $?",
                    Box::new(c.checkpoint_ns.clone()),
                    Type::TEXT,
                    &mut wheres,
                );
            }
            if let Some(id) = &c.checkpoint_id {
                arg(
                    "checkpoint_id = $?",
                    Box::new(id.clone()),
                    Type::TEXT,
                    &mut wheres,
                );
            }
        }
        if let Some(f) = filter {
            arg(
                "metadata @> $?",
                Box::new(Value::Object(f.clone())),
                Type::JSONB,
                &mut wheres,
            );
        }
        // a `before` without a checkpoint id compares with NULL and matches no row, as in upstream's `PostgresSaver`
        if let Some(b) = before {
            arg(
                "checkpoint_id < $?",
                Box::new(b.checkpoint_id.clone()),
                Type::TEXT,
                &mut wheres,
            );
        }
        let mut sql = SELECT_SQL.to_string();
        if !wheres.is_empty() {
            sql.push_str(&format!("WHERE {}", wheres.join(" AND ")));
        }
        sql.push_str(" ORDER BY checkpoint_id DESC");
        if let Some(n) = limit {
            sql.push_str(&format!(" LIMIT {n}"));
        }
        let typed: Vec<(&(dyn ToSql + Sync), Type)> = params
            .iter()
            .map(|(p, ty)| (p.as_ref() as &(dyn ToSql + Sync), ty.clone()))
            .collect();
        let c = self.conn().await.map_err(pg_fail)?;
        let rows = c
            .client()
            .query_typed(&sql, &typed)
            .await
            .map_err(pg_fail)?;
        // each row's buffer goes as soon as its tuple is built
        Ok(rows.into_iter().map(|r| Self::tuple_row(&r)).collect())
    }

    pub(crate) async fn put_checkpoint(
        &self,
        config: &CheckpointConfig,
        checkpoint: Checkpoint,
        mut meta: Value,
        new_versions: &IndexMap<String, Value>,
    ) -> Result<CheckpointConfig, Error> {
        // `get_serializable_checkpoint_metadata`: no `writes`
        if let Some(m) = meta.as_object_mut() {
            m.remove("writes");
        }
        if self.shallow {
            return self
                .shallow_put_checkpoint(config, checkpoint, meta, new_versions)
                .await;
        }
        let (thread, ns) = (&config.thread_id, &config.checkpoint_ns);
        // primitives inline in the checkpoint JSONB, other values as blobs
        let mut inline = Map::new();
        let mut blob_values: HashMap<&str, &Typed> = HashMap::new();
        for (k, t) in &checkpoint.channel_values {
            match primitive(t) {
                Some(v) => {
                    inline.insert(k.clone(), v);
                }
                None => {
                    blob_values.insert(k, t);
                }
            }
        }
        let mut body = checkpoint.extra.clone();
        body.insert("v".into(), json!(checkpoint.v));
        body.insert("ts".into(), json!(checkpoint.ts));
        body.insert("id".into(), json!(checkpoint.id));
        body.insert("channel_values".into(), Value::Object(inline));
        body.insert(
            "channel_versions".into(),
            json!(checkpoint.channel_versions),
        );
        body.insert("versions_seen".into(), json!(checkpoint.versions_seen));
        body.insert(
            "updated_channels".into(),
            json!(checkpoint.updated_channels),
        );
        let body = Value::Object(body);
        let blobs: Vec<(String, String, String, Vec<u8>)> = new_versions
            .iter()
            .filter_map(|(k, v)| {
                blob_values
                    .get(k.as_str())
                    .map(|t| (k.clone(), ver_text(v), t.kind.to_string(), t.data.clone()))
            })
            .collect();
        let parent = config.checkpoint_id.clone();
        self.save(Save::Put {
            thread: thread.clone(),
            ns: ns.clone(),
            id: checkpoint.id.clone(),
            parent,
            body,
            meta,
            blobs,
        })
        .await?;
        Ok(CheckpointConfig::new(thread, ns, Some(&checkpoint.id)))
    }

    pub(crate) async fn put_writes_typed(
        &self,
        config: &CheckpointConfig,
        writes: &[(String, Typed)],
        task_id: &str,
        task_path: &str,
    ) -> Result<(), Error> {
        let Some(id) = &config.checkpoint_id else {
            return Ok(());
        };
        let all_special = writes.iter().all(|(c, _)| special_idx(c).is_some());
        let idxs: Vec<i32> = writes
            .iter()
            .enumerate()
            .map(|(i, (c, _))| special_idx(c).unwrap_or(i as i64) as i32)
            .collect();
        let chans: Vec<&str> = writes.iter().map(|w| w.0.as_str()).collect();
        let types: Vec<&str> = writes.iter().map(|w| &*w.1.kind).collect();
        let blobs: Vec<&[u8]> = writes.iter().map(|w| w.1.data.as_slice()).collect();
        if self.shallow {
            let r: Vec<(i32, &str, &str, &[u8])> = (0..idxs.len())
                .map(|i| (idxs[i], chans[i], types[i], blobs[i]))
                .collect();
            return self
                .shallow_put_writes_rows(
                    &config.thread_id,
                    &config.checkpoint_ns,
                    id,
                    task_id,
                    task_path,
                    &r,
                    all_special,
                )
                .await
                .map_err(pg_fail);
        }
        let rows = (0..idxs.len())
            .map(|i| {
                (
                    idxs[i],
                    chans[i].to_string(),
                    types[i].to_string(),
                    blobs[i].to_vec(),
                )
            })
            .collect();
        self.save(Save::Writes {
            thread: config.thread_id.clone(),
            ns: config.checkpoint_ns.clone(),
            ckpt: id.clone(),
            task: task_id.into(),
            path: task_path.into(),
            upsert: all_special,
            rows,
        })
        .await
    }

    pub(crate) async fn delete_thread(&self, thread: &str) -> Result<(), Error> {
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(
                "WITH a AS (DELETE FROM checkpoints WHERE thread_id = $1), b AS (DELETE FROM checkpoint_blobs WHERE thread_id = $1)
                 DELETE FROM checkpoint_writes WHERE thread_id = $1",
                &[&thread],
            )
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }

    pub(crate) async fn delete_for_runs(&self, run_ids: &[String]) -> Result<(), Error> {
        if run_ids.is_empty() {
            return Ok(());
        }
        if self.shallow {
            return self.shallow_delete_for_runs(run_ids).await;
        }
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(
                "WITH d AS (DELETE FROM checkpoints WHERE metadata->>'run_id' = ANY($1)
                     RETURNING thread_id, checkpoint_ns, checkpoint_id)
                 DELETE FROM checkpoint_writes w USING d
                 WHERE w.thread_id = d.thread_id AND w.checkpoint_ns = d.checkpoint_ns AND w.checkpoint_id = d.checkpoint_id",
                &[&run_ids],
            )
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }

    pub(crate) async fn copy_thread(&self, source: &str, target: &str) -> Result<(), Error> {
        if self.shallow {
            return self.shallow_copy_thread(source, target).await;
        }
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(
                "WITH a AS (
                    INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint_id, parent_checkpoint_id, checkpoint, metadata)
                    SELECT $2, checkpoint_ns, checkpoint_id, parent_checkpoint_id, checkpoint, metadata FROM checkpoints WHERE thread_id = $1
                    ON CONFLICT DO NOTHING),
                 b AS (
                    INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, version, type, blob)
                    SELECT $2, checkpoint_ns, channel, version, type, blob FROM checkpoint_blobs WHERE thread_id = $1
                    ON CONFLICT DO NOTHING)
                 INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
                 SELECT $2, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob FROM checkpoint_writes WHERE thread_id = $1
                 ON CONFLICT DO NOTHING",
                &[&source, &target],
            )
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }

    /// `prune(thread_ids, strategy=…)` with upstream's errors: `NotImplementedError` for a
    /// `keep_latest` of a thread that uses a `DeltaChannel`, database errors as `OperationalError`
    /// (keep_latest) or `CheckpointSaverError`.
    pub async fn prune(&self, thread_ids: &[String], strategy: PruneStrategy) -> Result<(), Error> {
        if thread_ids.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = thread_ids.iter().map(String::as_str).collect();
        if self.shallow {
            return self.shallow_prune(&ids, strategy).await;
        }
        match strategy {
            PruneStrategy::Delete => self
                .first()
                .await
                .map_err(pg_fail)?
                .client()
                .execute(
                    "WITH a AS (DELETE FROM checkpoints WHERE thread_id = ANY($1)), b AS (DELETE FROM checkpoint_blobs WHERE thread_id = ANY($1))
                     DELETE FROM checkpoint_writes WHERE thread_id = ANY($1)",
                    &[&ids],
                )
                .await
                .map(|_| ())
                .map_err(pg_fail),
            PruneStrategy::KeepLatest => self.keep_latest(&ids).await,
        }
    }

    /// `_refuse_delta_threads` over all threads, then `_keep_latest` per thread, each in one
    /// `REPEATABLE READ` transaction.
    async fn keep_latest(&self, ids: &[&str]) -> Result<(), Error> {
        let c0 = self.first().await.map_err(pg_fail)?;
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        // on a task of its own: a caller that gives up mid-way leaves no transaction open on the
        // connection (on a shared pool the next records write would run inside it)
        let work = tokio::spawn(async move {
            let c = c0.client();
            let pgf = |e: tokio_postgres::Error| fail("OperationalError", pg_message(&e));
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            refuse_delta_threads(c, &ids).await?;
            for t in ids {
                c.batch_execute("BEGIN").await.map_err(pgf)?;
                let r = keep_latest_thread(c, t).await;
                match &r {
                    Ok(()) => c.batch_execute("COMMIT").await.map_err(pgf)?,
                    Err(_) => {
                        let _ = c.batch_execute("ROLLBACK").await;
                    }
                }
                r?;
            }
            Ok(())
        });
        work.await
            .map_err(|e| fail("OperationalError", e.to_string()))?
    }

    /// The base contract's walk: ancestors via `parent_config`, nearest first, read in one
    /// statement ([`DELTA_SQL`]). A shallow checkpoint has no parent.
    pub(crate) async fn delta_channel_history(
        &self,
        config: &CheckpointConfig,
        channels: &[String],
    ) -> Result<IndexMap<String, DeltaHistory>, Error> {
        let mut out: IndexMap<String, DeltaHistory> = channels
            .iter()
            .map(|c| (c.clone(), DeltaHistory::default()))
            .collect();
        if channels.is_empty() || self.shallow {
            return Ok(out);
        }
        let c = self.conn().await.map_err(pg_fail)?;
        let rows = c
            .query(
                Q::Delta,
                &[
                    &config.thread_id,
                    &config.checkpoint_ns,
                    &channels,
                    &config.checkpoint_id,
                ],
            )
            .await
            .map_err(pg_fail)?;
        let mut remaining: Vec<String> = channels.to_vec();
        let mut collected: HashMap<String, Vec<PendingWrite>> = HashMap::new();
        for t in rows.iter().map(Self::tuple_row) {
            for w in t.pending_writes.iter().rev() {
                if remaining.contains(&w.channel) {
                    collected
                        .entry(w.channel.clone())
                        .or_default()
                        .push(w.clone());
                }
            }
            remaining.retain(|ch| match t.checkpoint.channel_values.get(ch) {
                Some(v) => {
                    out[ch.as_str()].seed = Some(v.clone());
                    false
                }
                None => true,
            });
        }
        for (ch, mut w) in collected {
            w.reverse();
            out[ch.as_str()].writes = w;
        }
        Ok(out)
    }
}

// ------------------------------------------------------------------------------ shallow

/// A row's `bytea[]` array column, flattened.
fn flat_array(row: &tokio_postgres::Row, col: &str) -> Vec<Option<Vec<u8>>> {
    let a: Option<Array<Option<Vec<u8>>>> = row.get(col);
    a.map(|a| a.into_iter().collect()).unwrap_or_default()
}

fn utf8(b: &Option<Vec<u8>>) -> String {
    String::from_utf8_lossy(b.as_deref().unwrap_or_default()).into_owned()
}

/// `pending_writes` as (task_path, task_id, idx, write), in `writes_sort_key` order.
fn sorted_writes(flat: &[Option<Vec<u8>>]) -> Vec<PendingWrite> {
    let mut out: Vec<(String, String, i64, PendingWrite)> = flat
        .chunks(6)
        .map(|w| {
            let pw = PendingWrite {
                task_id: utf8(&w[0]),
                channel: utf8(&w[1]),
                value: PgSaver::typed_of(w[2].as_deref().unwrap_or_default(), w[3].as_deref()),
            };
            (
                utf8(&w[4]),
                utf8(&w[0]),
                utf8(&w[5]).parse().unwrap_or(0),
                pw,
            )
        })
        .collect();
    out.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
    out.into_iter().map(|w| w.3).collect()
}

impl PgSaver {
    /// shallow.py `_search_where` + `LIMIT` (no `ORDER BY`: one row per namespace). A config
    /// checkpoint id or `before` names the `checkpoint_id` column, which the shallow table lacks:
    /// the query fails, as upstream's does.
    fn shallow_query(
        config: Option<&CheckpointConfig>,
        filter: Option<&Map<String, Value>>,
        before: Option<&CheckpointConfig>,
        limit: Option<usize>,
    ) -> (String, Vec<Box<dyn ToSql + Sync + Send>>) {
        let mut wheres: Vec<String> = Vec::new();
        let mut params: Vec<Box<dyn ToSql + Sync + Send>> = Vec::new();
        let mut arg = |w: &str, p: Box<dyn ToSql + Sync + Send>| {
            params.push(p);
            wheres.push(w.replace("$?", &format!("${}", params.len())));
        };
        if let Some(c) = config {
            arg("thread_id = $?", Box::new(c.thread_id.clone()));
            if !c.any_ns {
                arg("checkpoint_ns = $?", Box::new(c.checkpoint_ns.clone()));
            }
            if let Some(id) = &c.checkpoint_id {
                arg("checkpoint_id = $?", Box::new(id.clone()));
            }
        }
        if let Some(f) = filter.filter(|f| !f.is_empty()) {
            arg("metadata @> $?", Box::new(Value::Object(f.clone())));
        }
        if let Some(b) = before {
            arg("checkpoint_id < $?", Box::new(b.checkpoint_id.clone()));
        }
        let mut sql = SHALLOW_SELECT_SQL.to_string();
        if !wheres.is_empty() {
            sql.push_str(&format!("WHERE {}", wheres.join(" AND ")));
        }
        if let Some(n) = limit {
            params.push(Box::new(n as i64));
            sql.push_str(&format!(" LIMIT ${}", params.len()));
        }
        (sql, params)
    }

    async fn shallow_rows(
        &self,
        config: Option<&CheckpointConfig>,
        filter: Option<&Map<String, Value>>,
        before: Option<&CheckpointConfig>,
        limit: Option<usize>,
    ) -> Result<Vec<tokio_postgres::Row>, Error> {
        let (sql, params) = Self::shallow_query(config, filter, before, limit);
        let refs: Vec<&(dyn ToSql + Sync)> = params
            .iter()
            .map(|p| p.as_ref() as &(dyn ToSql + Sync))
            .collect();
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .query(&sql, &refs)
            .await
            .map_err(pg_fail)
    }

    /// shallow.py `get_tuple`: the namespace's one checkpoint; a config checkpoint id is ignored.
    async fn shallow_row(
        &self,
        thread: &str,
        ns: &str,
    ) -> Result<Option<tokio_postgres::Row>, Error> {
        let sql = format!("{SHALLOW_SELECT_SQL}WHERE thread_id = $1 AND checkpoint_ns = $2");
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .query_opt(&sql, &[&thread, &ns])
            .await
            .map_err(pg_fail)
    }

    /// A shallow row as a `CheckpointTuple`: values from the blobs, `pending_sends` (as
    /// `[type, base64]` pairs) from the namespace's `__pregel_tasks` writes, no parent.
    fn shallow_tuple(row: &tokio_postgres::Row) -> CheckpointTuple {
        let thread: String = row.get("thread_id");
        let ns: String = row.get("checkpoint_ns");
        let body: Value = row.get("checkpoint");
        let meta: Value = row.get("metadata");
        let mut cp = Checkpoint::default();
        for (k, v) in body.as_object().cloned().unwrap_or_default() {
            match k.as_str() {
                "v" => cp.v = v.as_i64().unwrap_or(1),
                "id" => cp.id = v.as_str().unwrap_or_default().to_string(),
                "ts" => cp.ts = v.as_str().unwrap_or_default().to_string(),
                "channel_values" => {}
                "channel_versions" => {
                    cp.channel_versions = v
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .collect()
                }
                "versions_seen" => {
                    cp.versions_seen = v
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(n, s)| {
                            (
                                n,
                                s.as_object()
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .collect(),
                            )
                        })
                        .collect()
                }
                "updated_channels" => cp.updated_channels = serde_json::from_value(v).ok(),
                _ => {
                    cp.extra.insert(k, v);
                }
            }
        }
        for t in flat_array(row, "channel_values").chunks(3) {
            let typed = Self::typed_of(t[1].as_deref().unwrap_or_default(), t[2].as_deref());
            if !typed.is_empty_marker() {
                cp.channel_values.insert(utf8(&t[0]), typed);
            }
        }
        let sends: Vec<Value> = flat_array(row, "pending_sends")
            .chunks(2)
            .map(|s| json!([utf8(&s[0]), b64(s[1].as_deref().unwrap_or_default())]))
            .collect();
        cp.extra.insert("pending_sends".into(), Value::Array(sends));
        let id = cp.id.clone();
        CheckpointTuple {
            config: CheckpointConfig::new(&thread, &ns, Some(&id)),
            checkpoint: cp,
            metadata: meta,
            parent_config: None,
            pending_writes: sorted_writes(&flat_array(row, "pending_writes")),
        }
    }

    /// A shallow row for the engine (values decoded, no parent).
    fn shallow_loaded(&self, row: &tokio_postgres::Row) -> Loaded {
        let body: Value = row.get("checkpoint");
        let mut values: IndexMap<String, Value> = IndexMap::new();
        for t in flat_array(row, "channel_values").chunks(3) {
            if let Some(v) = self.untyped(t[1].as_deref().unwrap_or_default(), t[2].as_deref()) {
                values.insert(utf8(&t[0]), v);
            }
        }
        let pending = sorted_writes(&flat_array(row, "pending_writes"))
            .into_iter()
            .map(|w| {
                let v = self
                    .untyped(w.value.kind.as_bytes(), Some(&w.value.data))
                    .unwrap_or(Value::Null);
                (w.task_id, w.channel, v)
            })
            .collect();
        Loaded {
            parent: None,
            ckpt: Ckpt::from_stored(
                body["id"].as_str().unwrap_or_default().to_string(),
                body["ts"].as_str().unwrap_or_default().to_string(),
                body.get("channel_versions"),
                body.get("versions_seen"),
                body.get("updated_channels")
                    .and_then(|u| serde_json::from_value(u.clone()).ok()),
            ),
            meta: row.get("metadata"),
            values,
            pending,
        }
    }

    /// shallow.py `put`: the checkpoint without `channel_values`; every channel in
    /// `new_versions` as its one blob row (`("empty", None)` when it has no value).
    async fn shallow_put_rows(
        &self,
        thread: &str,
        ns: &str,
        id: &str,
        parent: Option<&str>,
        body: &Value,
        meta: &Value,
        blobs: &[(String, String, Option<Vec<u8>>)],
    ) -> Result<(), tokio_postgres::Error> {
        let chans: Vec<&str> = blobs.iter().map(|r| r.0.as_str()).collect();
        let types: Vec<&str> = blobs.iter().map(|r| r.1.as_str()).collect();
        let data: Vec<Option<&[u8]>> = blobs.iter().map(|r| r.2.as_deref()).collect();
        let parent = parent.unwrap_or("");
        let p: [&(dyn ToSql + Sync); 9] = [
            &thread, &ns, &id, &parent, body, meta, &chans, &types, &data,
        ];
        self.first()
            .await?
            .client()
            .execute(SHALLOW_PUT_SQL, &p)
            .await
            .map(|_| ())
    }

    async fn shallow_put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error> {
        let body = json!({
            "v": 4, "ts": ck.ts.text(), "id": ck.id, "channel_versions": ck.versions_json(),
            "versions_seen": ck.seen_json(), "updated_channels": ck.updated,
        });
        let vals: HashMap<&str, &CVal> = values.iter().map(|(k, v)| (k.as_str(), v)).collect();
        let blobs: Vec<(String, String, Option<Vec<u8>>)> = new_versions
            .iter()
            .map(|(k, _)| match vals.get(k.as_str()) {
                Some(v) => {
                    let (t, b) = self.typed(k, v);
                    (k.clone(), t, Some(b))
                }
                None => (k.clone(), "empty".to_string(), None),
            })
            .collect();
        self.shallow_put_rows(thread, ns, &ck.id, parent, &body, meta, &blobs)
            .await
            .map_err(pg_fail)
    }

    async fn shallow_put_checkpoint(
        &self,
        config: &CheckpointConfig,
        checkpoint: Checkpoint,
        meta: Value,
        new_versions: &IndexMap<String, Value>,
    ) -> Result<CheckpointConfig, Error> {
        let mut body = checkpoint.extra.clone();
        body.insert("v".into(), json!(checkpoint.v));
        body.insert("ts".into(), json!(checkpoint.ts));
        body.insert("id".into(), json!(checkpoint.id));
        body.insert(
            "channel_versions".into(),
            json!(checkpoint.channel_versions),
        );
        body.insert("versions_seen".into(), json!(checkpoint.versions_seen));
        body.insert(
            "updated_channels".into(),
            json!(checkpoint.updated_channels),
        );
        let blobs: Vec<(String, String, Option<Vec<u8>>)> = new_versions
            .keys()
            .map(|k| match checkpoint.channel_values.get(k) {
                Some(t) => (k.clone(), t.kind.to_string(), Some(t.data.clone())),
                None => (k.clone(), "empty".to_string(), None),
            })
            .collect();
        let (thread, ns) = (&config.thread_id, &config.checkpoint_ns);
        self.shallow_put_rows(
            thread,
            ns,
            &checkpoint.id,
            config.checkpoint_id.as_deref(),
            &Value::Object(body),
            &meta,
            &blobs,
        )
        .await
        .map_err(pg_fail)?;
        Ok(CheckpointConfig::new(thread, ns, Some(&checkpoint.id)))
    }

    /// `put_writes` (the same SQL as the full saver's, unprepared).
    async fn shallow_put_writes_rows(
        &self,
        thread: &str,
        ns: &str,
        id: &str,
        task_id: &str,
        task_path: &str,
        rows: &[(i32, &str, &str, &[u8])],
        all_special: bool,
    ) -> Result<(), tokio_postgres::Error> {
        let sql = if all_special {
            format!(
                "{WRITES_SELECT} DO UPDATE SET channel = EXCLUDED.channel, type = EXCLUDED.type, blob = EXCLUDED.blob"
            )
        } else {
            format!("{WRITES_SELECT} DO NOTHING")
        };
        let idxs: Vec<i32> = rows.iter().map(|r| r.0).collect();
        let chans: Vec<&str> = rows.iter().map(|r| r.1).collect();
        let types: Vec<&str> = rows.iter().map(|r| r.2).collect();
        let blobs: Vec<&[u8]> = rows.iter().map(|r| r.3).collect();
        let p: [&(dyn ToSql + Sync); 9] = [
            &thread, &ns, &id, &task_id, &task_path, &idxs, &chans, &types, &blobs,
        ];
        self.first()
            .await?
            .client()
            .execute(&sql, &p)
            .await
            .map(|_| ())
    }

    /// Upstream's shallow saver has no `delete_for_runs` (`NotImplementedError`); here the
    /// checkpoints whose metadata `run_id` is one of these go, with their writes.
    async fn shallow_delete_for_runs(&self, run_ids: &[String]) -> Result<(), Error> {
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(
                "WITH d AS (DELETE FROM checkpoints WHERE metadata->>'run_id' = ANY($1)
                     RETURNING thread_id, checkpoint_ns, checkpoint->>'id' AS checkpoint_id)
                 DELETE FROM checkpoint_writes w USING d
                 WHERE w.thread_id = d.thread_id AND w.checkpoint_ns = d.checkpoint_ns AND w.checkpoint_id = d.checkpoint_id",
                &[&run_ids],
            )
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }

    /// Upstream's shallow saver has no `copy_thread` (`NotImplementedError`); here the rows of
    /// the shallow tables are copied.
    async fn shallow_copy_thread(&self, source: &str, target: &str) -> Result<(), Error> {
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(
                "WITH a AS (
                    INSERT INTO checkpoints (thread_id, checkpoint_ns, checkpoint, metadata)
                    SELECT $2, checkpoint_ns, checkpoint, metadata FROM checkpoints WHERE thread_id = $1
                    ON CONFLICT DO NOTHING),
                 b AS (
                    INSERT INTO checkpoint_blobs (thread_id, checkpoint_ns, channel, type, blob)
                    SELECT $2, checkpoint_ns, channel, type, blob FROM checkpoint_blobs WHERE thread_id = $1
                    ON CONFLICT DO NOTHING)
                 INSERT INTO checkpoint_writes (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob)
                 SELECT $2, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, blob FROM checkpoint_writes WHERE thread_id = $1
                 ON CONFLICT DO NOTHING",
                &[&source, &target],
            )
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }

    /// Upstream's shallow saver has no `prune` (`NotImplementedError`); here `keep_latest` drops
    /// the writes of checkpoints other than the kept one, `delete` drops the threads.
    async fn shallow_prune(&self, ids: &[&str], strategy: PruneStrategy) -> Result<(), Error> {
        let sql = match strategy {
            PruneStrategy::Delete => {
                "WITH a AS (DELETE FROM checkpoints WHERE thread_id = ANY($1)), b AS (DELETE FROM checkpoint_blobs WHERE thread_id = ANY($1))
                 DELETE FROM checkpoint_writes WHERE thread_id = ANY($1)"
            }
            PruneStrategy::KeepLatest => {
                "DELETE FROM checkpoint_writes w WHERE w.thread_id = ANY($1) AND NOT EXISTS (
                    SELECT 1 FROM checkpoints c WHERE c.thread_id = w.thread_id AND c.checkpoint_ns = w.checkpoint_ns
                    AND c.checkpoint->>'id' = w.checkpoint_id)"
            }
        };
        self.first()
            .await
            .map_err(pg_fail)?
            .client()
            .execute(sql, &[&ids])
            .await
            .map(|_| ())
            .map_err(pg_fail)
    }
}

/// A primitive value's JSON (inlined in the checkpoint row), if the typed value is one.
fn primitive(t: &Typed) -> Option<Value> {
    match &*t.kind {
        "null" => Some(Value::Null),
        "msgpack" => match rmp_serde::from_slice::<Value>(&t.data).ok()? {
            v @ (Value::Bool(_) | Value::Number(_) | Value::String(_)) => Some(v),
            _ => None,
        },
        _ => None,
    }
}

/// A version as the `version` text column holds it (`str(version)`).
fn ver_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------------------ keep_latest

/// `PRUNE_DELTA_THREADS_SQL`: threads with `DeltaChannel` counters / markers, or an inline
/// `true` snapshot marker with a blob behind it.
const PRUNE_DELTA_THREADS_SQL: &str = "
SELECT thread_id FROM checkpoints
WHERE thread_id = ANY($1) AND (
    metadata ? 'counters_since_delta_snapshot'
    OR metadata ? 'delta_writes_versioned'
)
UNION
SELECT c.thread_id
FROM checkpoints c
CROSS JOIN LATERAL jsonb_each(c.checkpoint -> 'channel_values') AS v
CROSS JOIN LATERAL (
    SELECT 1 FROM checkpoint_blobs b
    WHERE b.thread_id = c.thread_id
    AND b.checkpoint_ns = c.checkpoint_ns
    AND b.channel = v.key
    AND b.version = c.checkpoint -> 'channel_versions' ->> v.key
    LIMIT 1
) AS snapshot
WHERE c.thread_id = ANY($2) AND v.value = 'true'::jsonb
";

/// `PRUNE_HEADS_SQL`: per namespace the latest checkpoint, the parent it reads its pending
/// sends from when it predates v4, and the root checkpoint its subgraph call started from
/// (and whether that one is saved).
const PRUNE_HEADS_SQL: &str = "
SELECT
    h.checkpoint_ns,
    h.checkpoint_id AS head,
    CASE WHEN (c.checkpoint ->> 'v')::int < 4 AND EXISTS (
        SELECT 1 FROM checkpoint_writes w
        WHERE w.thread_id = $1
        AND w.checkpoint_ns = h.checkpoint_ns
        AND w.checkpoint_id = c.parent_checkpoint_id
        AND w.channel = '__pregel_tasks'
    ) THEN c.parent_checkpoint_id END AS sends_parent,
    c.metadata -> 'parents' ->> '' AS root,
    EXISTS (
        SELECT 1 FROM checkpoints r
        WHERE r.thread_id = $2 AND r.checkpoint_ns = ''
        AND r.checkpoint_id = c.metadata -> 'parents' ->> ''
    ) AS root_saved
FROM (
    SELECT DISTINCT ON (checkpoint_ns) checkpoint_ns, checkpoint_id
    FROM checkpoints
    WHERE thread_id = $3
    ORDER BY checkpoint_ns DESC, checkpoint_id DESC
) AS h
CROSS JOIN LATERAL (
    SELECT checkpoint, parent_checkpoint_id, metadata FROM checkpoints
    WHERE thread_id = $4
    AND checkpoint_ns = h.checkpoint_ns
    AND checkpoint_id = h.checkpoint_id
) AS c
";

const PRUNE_UNKEPT_SQL: &str = "
SELECT checkpoint_id FROM checkpoints
WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id <> ALL($3)
";

const PRUNE_WRITES_SQL: &str = "
DELETE FROM checkpoint_writes
WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id = ANY($3)
";

const PRUNE_CHECKPOINTS_SQL: &str = "
WITH deleted AS (
    DELETE FROM checkpoints
    WHERE thread_id = $1 AND checkpoint_ns = $2 AND checkpoint_id <> ALL($3)
    RETURNING checkpoint -> 'channel_versions' AS versions
)
SELECT DISTINCT v.key AS channel, v.value AS version
FROM deleted
CROSS JOIN LATERAL jsonb_each_text(deleted.versions) AS v
";

const PRUNE_PARENTS_SQL: &str = "
UPDATE checkpoints SET parent_checkpoint_id = NULL
WHERE thread_id = $1 AND checkpoint_ns = $2
AND checkpoint_id = ANY($3) AND parent_checkpoint_id <> ALL($4)
";

const PRUNE_REFERENCED_BLOBS_SQL: &str = "
SELECT DISTINCT v.key AS channel, v.value AS version
FROM checkpoints c
CROSS JOIN LATERAL jsonb_each_text(c.checkpoint -> 'channel_versions') AS v
WHERE c.thread_id = $1 AND c.checkpoint_ns = $2
";

const PRUNE_BLOBS_SQL: &str = "
DELETE FROM checkpoint_blobs
WHERE thread_id = $1 AND checkpoint_ns = $2 AND channel = $3 AND version = ANY($4)
";

const PRUNE_SUBGRAPH_CALLS_SQL: [&str; 3] = [
    "DELETE FROM checkpoints WHERE thread_id = $1 AND checkpoint_ns = ANY($2)",
    "DELETE FROM checkpoint_writes WHERE thread_id = $1 AND checkpoint_ns = ANY($2)",
    "DELETE FROM checkpoint_blobs WHERE thread_id = $1 AND checkpoint_ns = ANY($2)",
];

/// `_refuse_delta_threads`.
async fn refuse_delta_threads(c: &tokio_postgres::Client, ids: &[&str]) -> Result<(), Error> {
    let rows = c
        .query(PRUNE_DELTA_THREADS_SQL, &[&ids, &ids])
        .await
        .map_err(|e| fail("OperationalError", pg_message(&e)))?;
    let mut delta: Vec<String> = rows.iter().map(|r| r.get::<_, String>(0)).collect();
    delta.sort();
    delta.dedup();
    if !delta.is_empty() {
        return Err(fail(
            "NotImplementedError",
            format!(
                "keep_latest can't prune threads that use a DeltaChannel: {}",
                delta.join(", ")
            ),
        ));
    }
    Ok(())
}

/// `_keep_latest(thread_id)`: one thread, inside the caller's transaction.
async fn keep_latest_thread(c: &tokio_postgres::Client, t: &str) -> Result<(), Error> {
    let pgf = |e: tokio_postgres::Error| fail("OperationalError", pg_message(&e));
    c.batch_execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await
        .map_err(pgf)?;
    let heads = c
        .query(PRUNE_HEADS_SQL, &[&t, &t, &t, &t])
        .await
        .map_err(pgf)?;
    // a thread that started using a DeltaChannel after the batch check
    refuse_delta_threads(c, &[t]).await?;
    let mut kept: IndexMap<String, Vec<String>> = IndexMap::new();
    for h in &heads {
        let ns: String = h.get("checkpoint_ns");
        let ids: Vec<String> = [
            h.get::<_, Option<String>>("head"),
            h.get::<_, Option<String>>("sends_parent"),
        ]
        .into_iter()
        .flatten()
        .collect();
        kept.insert(ns, ids);
    }
    // a subgraph call's namespace (a task id after ":") goes with the root checkpoint it started
    // from, once that one is saved
    let root_kept = kept.get("").cloned().unwrap_or_default();
    let calls: Vec<String> = heads
        .iter()
        .filter(|h| {
            let ns: String = h.get("checkpoint_ns");
            let root: Option<String> = h.get("root");
            ns.contains(':')
                && h.get::<_, bool>("root_saved")
                && !root.is_some_and(|r| root_kept.contains(&r))
        })
        .map(|h| h.get::<_, String>("checkpoint_ns"))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if !calls.is_empty() {
        for sql in PRUNE_SUBGRAPH_CALLS_SQL {
            c.execute(sql, &[&t, &calls]).await.map_err(pgf)?;
        }
    }
    for (ns, ids) in &kept {
        if calls.contains(ns) {
            continue;
        }
        let unkept = c
            .query(PRUNE_UNKEPT_SQL, &[&t, ns, ids])
            .await
            .map_err(pgf)?;
        if !unkept.is_empty() {
            let deleted: Vec<String> = unkept.iter().map(|r| r.get::<_, String>(0)).collect();
            c.execute(PRUNE_WRITES_SQL, &[&t, ns, &deleted])
                .await
                .map_err(pgf)?;
        }
        let freed = c
            .query(PRUNE_CHECKPOINTS_SQL, &[&t, ns, ids])
            .await
            .map_err(pgf)?;
        c.execute(PRUNE_PARENTS_SQL, &[&t, ns, ids, ids])
            .await
            .map_err(pgf)?;
        if !freed.is_empty() {
            let referenced = c
                .query(PRUNE_REFERENCED_BLOBS_SQL, &[&t, ns])
                .await
                .map_err(pgf)?;
            // `_garbage_blobs`: blobs a deleted checkpoint used and no kept one does
            let keep: std::collections::HashSet<(String, String)> = referenced
                .iter()
                .map(|r| (r.get::<_, String>("channel"), r.get::<_, String>("version")))
                .collect();
            let mut garbage: IndexMap<String, Vec<String>> = IndexMap::new();
            for r in &freed {
                let (ch, v): (String, String) = (r.get("channel"), r.get("version"));
                if !keep.contains(&(ch.clone(), v.clone())) {
                    garbage.entry(ch).or_default().push(v);
                }
            }
            for (ch, versions) in garbage {
                c.execute(PRUNE_BLOBS_SQL, &[&t, ns, &ch, &versions])
                    .await
                    .map_err(pgf)?;
            }
        }
    }
    Ok(())
}

quantum_agent_checkpoint::async_checkpoint_saver!(PgSaver, messages_tuple);

#[cfg(test)]
mod tests {
    use super::*;

    /// No connection in time (a budget's permit wait or a dial timing out: tokio-postgres's
    /// timeout kind) is transient: the run is retried, not failed (soak90-enc-d5d3, a 40 s stall:
    /// a taken-over run ended in `error` with a tool call left unanswered on its thread).
    #[test]
    fn a_connection_timeout_is_transient() {
        let f = pg_fail(tokio_postgres::Error::__private_api_timeout());
        assert!(is_transient(&f), "{}", f.str_py());
        assert!(!is_transient(&fail(
            "CheckpointSaverError",
            "duplicate key value (SQLSTATE 23505)"
        )));
    }
}
