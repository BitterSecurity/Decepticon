//! `PostgresStore` reads and writes the `store`, `store_vectors`, `store_migrations`,
//! and `vector_migrations` tables using compatible row contents and SQL.
//!
//! SQL parameters use `$n` and explicit types where tokio-postgres would otherwise infer
//! an unsupported type:
//! - query and stored vectors bind as `real[]`, then cast to pgvector;
//! - TTL intervals bind as text, and `ttl_minutes` binds as `float8`.
//!
//! Scoring, ordering and pagination run in SQL (pgvector).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, MutexGuard, Notify};
use tokio_postgres::types::ToSql;
#[cfg(not(feature = "tls"))]
use tokio_postgres::NoTls;
use tokio_postgres::{Client, Row, Statement};

use quantum_agent_checkpoint::base::BoxFuture;
use quantum_agent_checkpoint::store::base::{
    BaseStore, IndexConfig, IndexSpec, Item, MatchCondition, Op, OpResult, SearchItem,
    StoreValueCodec, TtlConfig, compare_values, get_text_at_path, py_json, tokenize_path,
    validate_op,
};
use quantum_agent_checkpoint::time::iso_from_micros;
use quantum_agent_checkpoint::value::*;

pub const MIGRATIONS: [&str; 4] = [
    "
CREATE TABLE IF NOT EXISTS store (
    -- 'prefix' represents the doc's 'namespace'
    prefix text NOT NULL,
    key text NOT NULL,
    value jsonb NOT NULL,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (prefix, key)
);
",
    "
-- For faster lookups by prefix
CREATE INDEX CONCURRENTLY IF NOT EXISTS store_prefix_idx ON store USING btree (prefix text_pattern_ops);
",
    "
-- Add expires_at column to store table
ALTER TABLE store
ADD COLUMN IF NOT EXISTS expires_at TIMESTAMP WITH TIME ZONE,
ADD COLUMN IF NOT EXISTS ttl_minutes INT;
",
    "
-- Add indexes for efficient TTL sweeping
CREATE INDEX IF NOT EXISTS idx_store_expires_at ON store (expires_at)
WHERE expires_at IS NOT NULL;
",
];

/// Upstream's `VECTOR_MIGRATIONS` SQL, with its `%(name)s` parameters.
pub const VECTOR_MIGRATIONS: [&str; 3] = [
    "
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector') THEN
        CREATE EXTENSION vector;
    END IF;
END $$;
",
    "
CREATE TABLE IF NOT EXISTS store_vectors (
    prefix text NOT NULL,
    key text NOT NULL,
    field_name text NOT NULL,
    embedding %(vector_type)s(%(dims)s),
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (prefix, key, field_name),
    FOREIGN KEY (prefix, key) REFERENCES store(prefix, key) ON DELETE CASCADE
);
",
    "
CREATE INDEX CONCURRENTLY IF NOT EXISTS store_vectors_embedding_idx ON store_vectors
    USING %(index_type)s (embedding %(ops)s)%(index_params)s;
",
];

/// The pgvector parts of `PostgresIndexConfig`: `distance_type` and `ann_index_config`, kept
/// raw and validated where upstream validates them (setup / search).
#[derive(Clone, Debug, Default)]
pub struct VectorOptions {
    /// `"cosine"` (default), `"l2"` or `"inner_product"`.
    pub distance_type: Option<String>,
    /// `{"kind", "vector_type", "m", "ef_construction", "lists" | "nlist"}`.
    pub ann_index_config: Option<Map<String, Value>>,
}

impl VectorOptions {
    fn distance(&self) -> &str {
        self.distance_type.as_deref().unwrap_or("cosine")
    }

    fn vector_type(&self) -> String {
        match self.ann_index_config.as_ref().and_then(|a| a.get("vector_type")) {
            None => "vector".into(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        }
    }

    /// `_get_vector_type_ops`.
    fn vector_type_ops(&self) -> Result<String, Error> {
        let vt = self.vector_type();
        if vt != "vector" && vt != "halfvec" {
            return Err(value_error(format!("Vector type must be 'vector' or 'halfvec', got {vt}")));
        }
        let suffix = match self.distance() {
            "l2" => "l2_ops",
            "inner_product" => "ip_ops",
            "cosine" => "cosine_ops",
            d => {
                return Err(value_error(format!(
                    "Vector type {vt} only supports 'l2', 'inner_product', or 'cosine' distance, got {d}"
                )));
            }
        };
        Ok(format!("{vt}_{suffix}"))
    }

    /// `_get_index_params`: the index kind and its sanitized integer parameters.
    fn index_params(&self) -> Result<(String, IndexMap<String, i64>), Error> {
        let raw = self.ann_index_config.clone().unwrap_or_default();
        let kind = match raw.get("kind") {
            None => "hnsw".to_string(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        if !matches!(kind.as_str(), "hnsw" | "ivfflat" | "flat") {
            return Err(value_error(format!("Invalid index kind for pgvector: {kind}. Expected 'hnsw', 'ivfflat', or 'flat'.")));
        }
        let allowed: &[&str] = if kind == "hnsw" { &["m", "ef_construction"] } else { &["lists", "nlist"] };
        let mut out = IndexMap::new();
        for (k, v) in &raw {
            if k == "kind" || k == "vector_type" || !allowed.contains(&k.as_str()) {
                continue;
            }
            let key = if k == "nlist" { "lists".to_string() } else { k.clone() };
            let iv = py_int(v).ok_or_else(|| {
                value_error(format!("Invalid index parameter value for {k}: {}", py_str(v)))
            })?;
            if iv <= 0 {
                continue;
            }
            out.insert(key, iv);
        }
        Ok((kind, out))
    }

    /// `get_distance_operator`: (score operator over `%s::{vector_type}`, final score expression).
    fn distance_operator(&self) -> (&'static str, &'static str) {
        match self.distance() {
            "l2" => ("sv.embedding <-> %s::real[]::{vt}", "-uniq.neg_score"),
            "inner_product" => ("sv.embedding <#> %s::real[]::{vt}", "-(uniq.neg_score)"),
            _ => ("sv.embedding <=> %s::real[]::{vt}", "1 - uniq.neg_score"),
        }
    }
}

/// Python `int(v)` on a JSON value.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)
        }),
        Value::Bool(b) => Some(*b as i64),
        Value::String(s) => s.trim().replace('_', "").parse().ok(),
        _ => None,
    }
}

fn value_error(msg: String) -> Error {
    Error::new("ValueError", msg)
}

/// Database errors carry their SQLSTATE (`"PgError"`, `"{code}|{message}"`) so bindings can
/// raise the matching psycopg error class.
fn pg(e: tokio_postgres::Error) -> Error {
    match e.as_db_error() {
        Some(db) => Error::new("PgError", format!("{}|{}", db.code().code(), db.message())),
        None => Error::new("OperationalError", e.to_string()),
    }
}

type Param = Box<dyn ToSql + Sync + Send>;

fn refs(params: &[Param]) -> Vec<&(dyn ToSql + Sync)> {
    params.iter().map(|p| p.as_ref() as &(dyn ToSql + Sync)).collect()
}

/// psycopg's positional `%s` placeholders as `$1..$n`.
fn numbered(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let mut n = 0;
    let mut rest = sql;
    while let Some(i) = rest.find("%s") {
        n += 1;
        out.push_str(&rest[..i]);
        out.push('$');
        out.push_str(&n.to_string());
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

/// A connection and its prepared statements by SQL text: each batch statement is one round
/// trip (bind + execute) after its first use, instead of a parse/describe round trip every time
/// (psycopg prepares a query it has seen `prepare_threshold` times).
///
/// Under a shared connection budget ([`PostgresStore::connect_budgeted`]) a slot past the first
/// is opened on demand and closed again when another component needs the permit (`c` is then
/// `None`; [`Inner::conn`] hands out opened ones only).
struct PgConn {
    c: Option<Client>,
    stmts: StdMutex<rustc_hash::FxHashMap<String, Statement>>,
    /// When a call last took it.
    used: std::time::Instant,
}

impl std::ops::Deref for PgConn {
    type Target = Client;
    fn deref(&self) -> &Client {
        self.c.as_ref().expect("an opened store connection")
    }
}

impl PgConn {
    async fn stmt(&self, sql: &str) -> Result<Statement, tokio_postgres::Error> {
        if let Some(s) = self.stmts.lock().unwrap_or_else(|p| p.into_inner()).get(sql) {
            return Ok(s.clone());
        }
        let s = (**self).prepare(sql).await?;
        let mut g = self.stmts.lock().unwrap_or_else(|p| p.into_inner());
        if g.len() >= 512 {
            g.clear();
        }
        g.insert(sql.to_string(), s.clone());
        Ok(s)
    }

    async fn cq(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<Row>, tokio_postgres::Error> {
        let st = self.stmt(sql).await?;
        (**self).query(&st, params).await
    }

    async fn cx(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<u64, tokio_postgres::Error> {
        let st = self.stmt(sql).await?;
        (**self).execute(&st, params).await
    }

    /// Prepared statements go stale when migrations change the tables.
    fn forget_statements(&self) {
        self.stmts.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

struct Inner {
    /// For redialing a connection the server closed (a restart).
    uri: String,
    /// [`PostgresStore::close`] ran: closed connections stay closed.
    closed: AtomicBool,
    /// Driver tasks of redialed connections (aborted on close / drop, with the first ones).
    redialed: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
    conns: Vec<Mutex<PgConn>>,
    /// A shared connection budget: (budget, the store's id in it, how long a call waits for a
    /// permit).
    budget: Option<(Arc<crate::budget::ConnBudget>, usize, Duration)>,
    next: AtomicUsize,
    index: Option<IndexConfig>,
    vec: VectorOptions,
    ttl: Option<TtlConfig>,
    omit_expired: AtomicBool,
    /// [`PostgresStore::with_value_codec`].
    codec: std::sync::RwLock<Option<Arc<dyn StoreValueCodec>>>,
}

struct Sweeper {
    stop: Arc<Notify>,
    done: mpsc::Receiver<()>,
    handle: tokio::task::JoinHandle<()>,
}

pub struct PostgresStore {
    inner: Arc<Inner>,
    rt: tokio::runtime::Handle,
    sweeper: StdMutex<Option<Sweeper>>,
    /// The connection driver tasks (aborting one closes its socket).
    drivers: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// One planned search: its SQL, parameters (`None`: the query vector) and vector-ness.
struct SearchPlan {
    idx: usize,
    sql: String,
    params: Vec<Option<Param>>,
    query: Option<String>,
    /// With a value codec, a filter is applied to the decoded values (then offset, limit and the
    /// TTL refresh of the results), not in SQL: (filter, limit, offset, refresh_ttl).
    post: Option<(Map<String, Value>, i64, i64, bool)>,
}

/// A deduplicated put: (namespace, key) → (value, index spec, ttl).
type Puts = IndexMap<(Vec<String>, String), (Option<Map<String, Value>>, IndexSpec, Option<f64>)>;

/// A list-namespaces op: (index, conditions, max_depth, limit, offset).
type ListOp = (usize, Vec<MatchCondition>, Option<usize>, i64, i64);

impl PostgresStore {
    /// `PostgresStore.from_conn_string(uri, index=…, ttl=…)` over `pool` connections (used
    /// round-robin, one batch per connection at a time). Must run inside a tokio runtime, which
    /// also hosts the TTL sweeper. Migrations run on [`PostgresStore::setup`] only, as upstream.
    pub async fn connect(
        uri: &str,
        pool: usize,
        index: Option<IndexConfig>,
        vec: VectorOptions,
        ttl: Option<TtlConfig>,
    ) -> Result<Self, Error> {
        let mut conns = Vec::with_capacity(pool.max(1));
        let mut drivers = Vec::with_capacity(pool.max(1));
        for _ in 0..pool.max(1) {
            let (client, conn) = {
                #[cfg(feature = "tls")]
                {
                    crate::tls::connect(uri).await
                }
                #[cfg(not(feature = "tls"))]
                {
                    tokio_postgres::connect(uri, NoTls).await
                }
            }
            .map_err(pg)?;
            drivers.push(tokio::spawn(async move {
                let _ = conn.await;
            }));
            conns.push(Mutex::new(PgConn { c: Some(client), stmts: StdMutex::new(Default::default()), used: std::time::Instant::now() }));
        }
        Ok(PostgresStore {
            inner: Arc::new(Inner { uri: uri.to_string(), closed: AtomicBool::new(false), redialed: StdMutex::new(Vec::new()),
                conns, budget: None, next: AtomicUsize::new(0), index, vec, ttl, omit_expired: AtomicBool::new(false),
                codec: Default::default(),
            }),
            rt: tokio::runtime::Handle::current(),
            sweeper: StdMutex::new(None),
            drivers: StdMutex::new(drivers),
        })
    }

    /// [`PostgresStore::connect`] with up to `pool` connections counted in `budget`, shared with
    /// the process's other components (upstream's store takes connections of the server's one
    /// pool): one opened now (waiting up to `wait` for a permit), the others when calls need
    /// them and a permit is free (else the call waits for a busy one), given up when idle and
    /// another component needs the permit.
    pub async fn connect_budgeted(
        uri: &str,
        pool: usize,
        budget: Arc<crate::budget::ConnBudget>,
        wait: Duration,
        index: Option<IndexConfig>,
        vec: VectorOptions,
        ttl: Option<TtlConfig>,
    ) -> Result<Self, Error> {
        let id = budget.id();
        let unopened = || Mutex::new(PgConn { c: None, stmts: StdMutex::new(Default::default()), used: std::time::Instant::now() });
        let inner = Arc::new(Inner {
            uri: uri.to_string(),
            closed: AtomicBool::new(false),
            redialed: StdMutex::new(Vec::new()),
            conns: (0..pool.max(1)).map(|_| unopened()).collect(),
            budget: Some((budget.clone(), id, wait)),
            next: AtomicUsize::new(0),
            index,
            vec,
            ttl,
            omit_expired: AtomicBool::new(false),
            codec: Default::default(),
        });
        // the first now: a database that cannot be reached fails the start, as `connect`
        drop(inner.conn().await?);
        let member: std::sync::Weak<dyn crate::budget::Reclaim> = Arc::downgrade(&(inner.clone() as Arc<dyn crate::budget::Reclaim>));
        budget.join(id, member);
        Ok(PostgresStore { inner, rt: tokio::runtime::Handle::current(), sweeper: StdMutex::new(None), drivers: StdMutex::new(Vec::new()) })
    }

    /// Close the connections (leaving `from_conn_string`); later batches fail.
    pub async fn close(&self) {
        if let Some(s) = self.sweeper.lock().unwrap_or_else(|p| p.into_inner()).take() {
            s.stop.notify_one();
            s.handle.abort();
        }
        self.inner.closed.store(true, Ordering::SeqCst);
        let mut drivers = std::mem::take(&mut *self.drivers.lock().unwrap_or_else(|p| p.into_inner()));
        drivers.extend(std::mem::take(&mut *self.inner.redialed.lock().unwrap_or_else(|p| p.into_inner())));
        for d in drivers {
            d.abort();
            let _ = d.await;
        }
    }

    /// Keep values through `codec` ([`StoreValueCodec`]): index text and embeddings come from the
    /// plaintext, the stored row holds `encode(value)`, reads return `decode(row)`, and search
    /// filters match the plaintext (evaluated after decoding, as a store that encrypts at rest
    /// in its core does).
    pub fn with_value_codec(self, codec: Arc<dyn StoreValueCodec>) -> Self {
        *self.inner.codec.write().unwrap_or_else(|p| p.into_inner()) = Some(codec);
        self
    }

    /// `ttl_config["omit_expired"]`: filter expired-but-unswept rows from reads.
    pub fn set_omit_expired(&self, on: bool) {
        self.inner.omit_expired.store(on, Ordering::Relaxed);
    }

    /// Run migrations (`setup()`), idempotent through `store_migrations` / `vector_migrations`.
    /// `migrations` overrides the store migrations (upstream's `store.MIGRATIONS = …`).
    pub async fn setup(&self, migrations: Option<Vec<String>>) -> Result<(), Error> {
        let out = self.setup_inner(migrations).await;
        for c in &self.inner.conns {
            c.lock().await.forget_statements();
        }
        out
    }

    async fn setup_inner(&self, migrations: Option<Vec<String>>) -> Result<(), Error> {
        let c = self.inner.conn().await?;
        let migs: Vec<String> = migrations.unwrap_or_else(|| MIGRATIONS.iter().map(|s| s.to_string()).collect());
        let version = get_version(&c, "store_migrations").await?;
        for (v, sql) in migs.iter().enumerate().skip((version + 1).max(0) as usize) {
            c.batch_execute(sql).await.map_err(pg)?;
            c.execute("INSERT INTO store_migrations (v) VALUES ($1)", &[&(v as i32)]).await.map_err(pg)?;
        }
        let Some(ix) = &self.inner.index else { return Ok(());
        };
        let vec = &self.inner.vec;
        let version = get_version(&c, "vector_migrations").await?;
        for (v, sql) in VECTOR_MIGRATIONS.iter().enumerate().skip((version + 1).max(0) as usize) {
            let sql = match v {
                1 => {
                    let vt = vec.vector_type();
                    if vt != "vector" && vt != "halfvec" {
                        return Err(value_error(format!("Invalid vector_type for pgvector: {vt}")));
                    }
                    sql.replace("%(vector_type)s", &vt).replace("%(dims)s", &ix.dims.to_string())
                }
                2 => {
                    // `condition`: no ANN index for "flat" (the version is not recorded either)
                    let (kind, params) = vec.index_params()?;
                    if kind == "flat" {
                        continue;
                    }
                    let ops = vec.vector_type_ops()?;
                    let with = if params.is_empty() {
                        String::new()
                    } else {
                        format!(" WITH ({})", params.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", "))
                    };
                    sql.replace("%(index_type)s", &kind).replace("%(ops)s", &ops).replace("%(index_params)s", &with)
                }
                _ => sql.to_string(),
            };
            c.batch_execute(&sql).await.map_err(pg)?;
            c.execute("INSERT INTO vector_migrations (v) VALUES ($1)", &[&(v as i32)]).await.map_err(pg)?;
        }
        Ok(())
    }

    /// Delete expired items; the number deleted.
    pub async fn sweep_ttl(&self) -> Result<u64, Error> {
        self.inner.sweep_ttl().await
    }

    /// Sweep expired items every `interval_minutes` (else the TTL config's
    /// `sweep_interval_minutes`, else 5) on the runtime. No-op without a TTL config; true when
    /// a sweeper is running afterwards.
    pub fn start_ttl_sweeper(&self, interval_minutes: Option<f64>) -> bool {
        let Some(ttl) = &self.inner.ttl else { return false;
        };
        let mut slot = self.sweeper.lock().unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().is_some_and(|s| !s.handle.is_finished()) {
            return true;
        }
        // Python `or` chain: 0 falls through
        let minutes = interval_minutes
            .filter(|m| *m != 0.0)
            .or(ttl.sweep_interval_minutes.filter(|m| *m != 0.0))
            .unwrap_or(5.0);
        let every = Duration::try_from_secs_f64((minutes * 60.0).max(0.0)).unwrap_or(Duration::from_secs(300));
        let stop = Arc::new(Notify::new());
        let (done_tx, done) = mpsc::channel::<()>();
        let inner = self.inner.clone();
        let stop2 = stop.clone();
        let handle = self.rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = stop2.notified() => break,
                    _ = tokio::time::sleep(every) => {
                        // upstream logs and keeps going on a failed sweep
                        let _ = inner.sweep_ttl().await;
                    }
                }
            }
            let _ = done_tx.send(());
        });
        *slot = Some(Sweeper { stop, done, handle });
        true
    }

    /// Stop the sweeper, waiting up to `timeout` (forever when `None`). True when it stopped or
    /// was not running. Blocking: call from outside the runtime.
    pub fn stop_ttl_sweeper(&self, timeout: Option<Duration>) -> bool {
        let mut slot = self.sweeper.lock().unwrap_or_else(|p| p.into_inner());
        let Some(s) = slot.take() else { return true };
        if s.handle.is_finished() {
            return true;
        }
        s.stop.notify_one();
        let stopped = match timeout {
            Some(t) => s.done.recv_timeout(t).is_ok(),
            None => s.done.recv().is_ok(),
        };
        if !stopped {
            *slot = Some(s);
        }
        stopped
    }

    pub async fn batch(&self, ops: Vec<Op>) -> Result<Vec<OpResult>, Error> {
        // `_group_ops`: the whole batch is rejected before any SQL runs
        for op in &ops {
            validate_op(op)?;
        }
        let inner = &*self.inner;
        let n = ops.len();
        let omit = inner.omit_expired.load(Ordering::Relaxed);
        let mut gets: Vec<(usize, Vec<String>, String, bool)> = Vec::new();
        let mut searches: Vec<SearchPlan> = Vec::new();
        let mut lists: Vec<ListOp> = Vec::new();
        let mut puts: Puts = IndexMap::new();
        let mut any_put = false;
        for (idx, op) in ops.into_iter().enumerate() {
            match op {
                Op::Get { namespace, key, refresh_ttl } => gets.push((idx, namespace, key, refresh_ttl)),
                Op::Search { namespace_prefix, filter, limit, offset, query, refresh_ttl } =>
                    searches.push(inner.plan_search(idx, &namespace_prefix, filter.as_ref(), limit, offset, query, refresh_ttl, omit)?),
                Op::ListNamespaces { match_conditions, max_depth, limit, offset } =>
                    lists.push((idx, match_conditions, max_depth, limit, offset)),
                Op::Put { namespace, key, value, index, ttl } => {
                    any_put = true;
                    // last write wins, at the first write's position (a Python dict update)
                    puts.insert((namespace, key), (value, index, ttl));
                }
            }
        }
        // Embeddings first (they need no database state): search queries in one call, then
        // put texts in one call, as upstream orders them.
        let mut query_vecs: Vec<Option<Vec<f32>>> = vec![None; searches.len()];
        let wanted: Vec<usize> = (0..searches.len()).filter(|i| searches[*i].query.is_some()).collect();
        if let (Some(ix), false) = (&inner.index, wanted.is_empty()) {
            let texts = wanted.iter().map(|i| searches[*i].query.clone().unwrap_or_default()).collect();
            let vecs = ix.embed.embed_documents(texts).await?;
            // `zip(..., strict=False)`
            for (i, v) in wanted.iter().zip(vecs) {
                query_vecs[*i] = Some(v);
            }
        }
        let vector_rows = inner.put_vectors(&puts).await?;
        // the codec sees the value after its index text was embedded
        if let Some(codec) = inner.codec() {
            for ((ns, key), (value, _, _)) in puts.iter_mut() {
                if let Some(v) = value.take() {
                    *value = Some(codec.encode(ns, key, v).map_err(value_error)?);
                }
            }
        }
        let lone_read = n == 1 && !any_put;
        let c = inner.conn().await?;
        let mut results: Vec<OpResult> = (0..n).map(|_| OpResult::None).collect();
        if gets.is_empty() && searches.is_empty() && lists.is_empty() {
            // puts only (nothing read): one round trip, as upstream's pipeline
            pipelined_puts(&c, puts, vector_rows).await?;
            return Ok(results);
        }
        let out = if lone_read {
            inner.run(&c, &mut results, gets, searches, query_vecs, lists, puts, vector_rows, omit).await
        } else {
            // BEGIN goes out with the batch's first statement (pipelined on the connection)
            let (begin, out) = tokio::join!(c.batch_execute("BEGIN"), inner.run(&c, &mut results, gets, searches, query_vecs, lists, puts, vector_rows, omit));
            begin.map_err(pg).and(out)
        };
        if !lone_read {
            match &out {
                Ok(()) => c.batch_execute("COMMIT").await.map_err(pg)?,
                Err(_) => {
                    let _ = c.batch_execute("ROLLBACK").await;
                }
            }
        }
        out?;
        Ok(results)
    }
}

impl crate::budget::Reclaim for Inner {
    /// An idle opened connection past the first (the budgeted store keeps slot 0 open).
    fn reclaim_idle(&self, idle: Duration) -> bool {
        if self.budget.is_none() {
            return false;
        }
        for c in self.conns.iter().skip(1).rev() {
            if let Ok(mut g) = c.try_lock()
                && g.c.is_some()
                && g.used.elapsed() >= idle
            {
                g.c = None;
                return true;
            }
        }
        false
    }
}

impl Drop for PostgresStore {
    fn drop(&mut self) {
        let mut slot = self.sweeper.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(s) = slot.take() {
            s.stop.notify_one();
            s.handle.abort();
        }
        for d in self.drivers.lock().unwrap_or_else(|p| p.into_inner()).drain(..) {
            d.abort();
        }
        for d in self.inner.redialed.lock().unwrap_or_else(|p| p.into_inner()).drain(..) {
            d.abort();
        }
    }
}

async fn get_version(c: &Client, table: &str) -> Result<i64, Error> {
    c.batch_execute(&format!(
        "
                CREATE TABLE IF NOT EXISTS {table} (
                    v INTEGER PRIMARY KEY
                )
            "
    ))
    .await
    .map_err(pg)?;
    let row = c.query_opt(&format!("SELECT v FROM {table} ORDER BY v DESC LIMIT 1"), &[]).await.map_err(pg)?;
    Ok(row.map(|r| r.get::<_, i32>(0) as i64).unwrap_or(-1))
}

impl Inner {
    /// A free connection if there is one, else wait on the next in turn. A connection the server
    /// closed (a restart) is redialed first, its prepared statements forgotten; after
    /// [`PostgresStore::close`] it stays closed (queries on it fail).
    async fn conn(&self) -> Result<MutexGuard<'_, PgConn>, Error> {
        let n = self.conns.len();
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let mut got = None;
        // an unopened slot (shared budget) is opened only when no opened one is free
        let mut spare = None;
        for i in 0..n {
            if let Ok(g) = self.conns[(start + i) % n].try_lock() {
                if g.c.is_some() {
                    got = Some(g);
                    break;
                }
                if spare.is_none() {
                    spare = Some(g);
                }
            }
        }
        if got.is_none()
            && let Some(g) = spare
            && let Some((b, id, _)) = &self.budget
        {
            match b.try_take() {
                Some(p) => {
                    let mut g = g;
                    self.open(&mut g, Some(p)).await?;
                    got = Some(g);
                }
                None => {
                    b.reclaim(*id, crate::budget::RECLAIM_IDLE);
                }
            }
        }
        let mut g = match got {
            Some(g) => g,
            None => {
                // the first opened slot in turn (slot 0 is kept open under a budget)
                let k = (0..n).map(|i| (start + i) % n).find(|&k| self.conns[k].try_lock().map(|g| g.c.is_some()).unwrap_or(true)).unwrap_or(0);
                self.conns[k].lock().await
            }
        };
        let dead = g.c.as_ref().is_none_or(|c| c.is_closed());
        if dead && !self.closed.load(Ordering::SeqCst) {
            // a closed connection's permit returned with its driver task
            let permit = match &self.budget {
                None => None,
                Some((b, id, wait)) => Some(b.take(*id, *wait).await.ok_or_else(|| Error::new("OperationalError", "couldn't get a connection after the pool timeout"))?),
            };
            self.open(&mut g, permit).await?;
        }
        if g.c.is_none() {
            return Err(Error::new("OperationalError", "the connection is closed"));
        }
        g.used = std::time::Instant::now();
        Ok(g)
    }

    /// Dial `g`'s connection (its driver holds `permit` until the connection ends).
    async fn open(&self, g: &mut PgConn, permit: Option<crate::budget::Permit>) -> Result<(), Error> {
        let (client, conn) = {
            #[cfg(feature = "tls")]
            {
                crate::tls::connect(&self.uri).await
            }
            #[cfg(not(feature = "tls"))]
            {
                tokio_postgres::connect(&self.uri, NoTls).await
            }
        }
        .map_err(pg)?;
        let mut r = self.redialed.lock().unwrap_or_else(|p| p.into_inner());
        r.retain(|h| !h.is_finished());
        r.push(crate::budget::spawn_counted(conn, permit));
        drop(r);
        g.c = Some(client);
        g.forget_statements();
        Ok(())
    }

    async fn sweep_ttl(&self) -> Result<u64, Error> {
        let c = self.conn().await?;
        c.execute(
            "
                DELETE FROM store
                WHERE expires_at IS NOT NULL AND expires_at < NOW()
                ",
            &[],
        )
        .await
        .map_err(pg)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        c: &PgConn,
        results: &mut [OpResult],
        gets: Vec<(usize, Vec<String>, String, bool)>,
        searches: Vec<SearchPlan>,
        query_vecs: Vec<Option<Vec<f32>>>,
        lists: Vec<ListOp>,
        puts: Puts,
        vector_rows: Vec<(String, String, String, Vec<f32>)>,
        omit: bool,
    ) -> Result<(), Error> {
        batch_get(c, results, gets, omit).await?;
        let codec = self.codec();
        for (plan, qv) in searches.into_iter().zip(query_vecs) {
            let params: Vec<Param> = plan
                .params
                .into_iter()
                .map(|p| match (p, &qv) {
                    (Some(p), _) => Ok(p),
                    (None, Some(v)) => Ok(Box::new(v.clone()) as Param),
                    // upstream would bind its placeholder object here
                    (None, None) => Err(Error::new("ProgrammingError", "cannot adapt type 'object'")),
                })
                .collect::<Result<_, _>>()?;
            let rows = c.cq(&plan.sql, &refs(&params)).await.map_err(pg)?;
            let mut items: Vec<SearchItem> =rows.iter().map(search_item).collect::<Result<_, _>>()?;
            if let Some(codec) = &codec {
                for it in items.iter_mut() {
                    let v = std::mem::take(&mut it.item.value);
                    it.item.value = codec
                        .decode(&it.item.namespace, &it.item.key, v)
                        .map_err(value_error)?;
                }
            }
            if let Some((filter, limit, offset, refresh)) = &plan.post {
                let mut kept = Vec::new();
                for it in items {
                    let mut ok = true;
                    for (k, fv) in filter {
                        if !compare_values(it.item.value.get(k), fv)? {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        kept.push(it);
                    }
                }
                items = kept
                    .into_iter()
                    .skip((*offset).max(0) as usize)
                    .take((*limit).max(0) as usize)
                    .collect();
                if *refresh && !items.is_empty() {
                    let prefixes: Vec<String> =
                        items.iter().map(|i| i.item.namespace.join(".")).collect();
                    let keys: Vec<String> = items.iter().map(|i| i.item.key.clone()).collect();
                    c.cx(
                        "UPDATE store s SET expires_at = NOW() + (s.ttl_minutes || ' minutes')::interval
                         FROM (SELECT unnest($1::text[]) AS prefix, unnest($2::text[]) AS key) r
                         WHERE s.prefix = r.prefix AND s.key = r.key AND s.ttl_minutes IS NOT NULL",
                        &[&prefixes, &keys],
                    )
                    .await
                    .map_err(pg)?;
                }
            }
            results[plan.idx] = OpResult::Items(items);
        }
        for (idx, conds, max_depth, limit, offset) in lists {
            results[idx] = OpResult::Namespaces(list_namespaces(c, &conds, max_depth, limit, offset, omit).await?);
        }
        if !puts.is_empty() {
            apply_puts(c, puts, vector_rows).await?;
        }
        if let Some(codec) = &codec {
            for r in results.iter_mut() {
                if let OpResult::Item(Some(it)) = r {
                    let v = std::mem::take(&mut it.value);
                    it.value = codec
                        .decode(&it.namespace, &it.key, v)
                        .map_err(value_error)?;
                }
            }
        }
        Ok(())
    }

    fn codec(&self) -> Option<Arc<dyn StoreValueCodec>> {
        self.codec.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// `_prepare_batch_search_queries` for one op.
    #[allow(clippy::too_many_arguments)]
    fn plan_search(
        &self,
        idx: usize,
        prefix: &[String],
        filter: Option<&Map<String, Value>>,
        limit: i64,
        offset: i64,
        query: Option<String>,
        refresh_ttl: bool,
        omit: bool,
    ) -> Result<SearchPlan, Error> {
        let expiry = if omit { "AND (store.expires_at IS NULL OR store.expires_at > NOW())" } else { ""
        };
        // with a value codec the stored JSON is not the plaintext: filter after decoding
        let post = match (self.codec().is_some(), filter.filter(|f| !f.is_empty())) {
            (true, Some(f)) => Some((f.clone(), limit, offset, refresh_ttl)),
            _ => None,
        };
        let (filter, limit, offset, refresh_ttl) = if post.is_some() {
            (None, 1i64 << 40, 0, false)
        } else {
            (filter, limit, offset, refresh_ttl)
        };
        let (clauses, filter_params) = filter_conditions(filter)?;
        let (ns_condition, ns_params): (String, Vec<Param>) = if prefix.is_empty() {
            ("TRUE".into(), Vec::new())
        } else {
            let path = prefix.join(".");
            let like = format!("{}.%", escape_like_literal(&path));
            (r"(store.prefix = %s OR store.prefix LIKE %s ESCAPE '\')".into(), vec![Box::new(path), Box::new(like)])
        };
        let extra = if clauses.is_empty() { String::new() } else { format!(" AND {}", clauses.join(" AND ")) };
        let mut params: Vec<Option<Param>> = Vec::new();
        let query = query.filter(|q| !q.is_empty());
        let vector = query.is_some() && self.index.is_some();
        let search_sql = if let (true, Some(ix)) = (vector, &self.index) {
            let (op, post) = self.vec.distance_operator();
            let vt = self.vec.vector_type();
            if vt != "vector" && vt != "halfvec" {
                return Err(value_error(format!("Invalid vector_type for pgvector: {vt}")));
            }
            let score = op.replace("{vt}", &vt);
            let fields = ix.fields.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| vec!["$".into()]);
            let estimate: i64 = fields.iter().map(|p| {
                    if p == "$" { 1 } else { tokenize_path(p).len() as i64
                    }
                }).sum();
            let expanded = limit * estimate * 2 + 1;
            params.push(None);
            params.extend(ns_params.into_iter().map(Some));
            params.extend(filter_params.into_iter().map(Some));
            params.push(None);
            params.push(Some(Box::new(expanded)));
            params.push(Some(Box::new(limit)));
            params.push(Some(Box::new(offset)));
            format!(
                "
                        WITH scored AS (

                        SELECT store.prefix, store.key, store.value, store.created_at, store.updated_at,
                            {score} AS neg_score
                        FROM store
                        JOIN store_vectors sv ON store.prefix = sv.prefix AND store.key = sv.key
                        WHERE {ns_condition} {extra} {expiry}
                        ORDER BY {score} ASC
                        LIMIT %s

                        )
                        SELECT uniq.prefix, uniq.key, uniq.value, uniq.created_at, uniq.updated_at,
                            {post} AS score
                        FROM (
                            SELECT DISTINCT ON (scored.prefix, scored.key)
                                scored.prefix, scored.key, scored.value, scored.created_at, scored.updated_at, scored.neg_score
                            FROM scored
                            ORDER BY scored.prefix, scored.key, scored.neg_score ASC
                        ) uniq
                        ORDER BY score DESC
                        LIMIT %s
                        OFFSET %s
                    "
            )
        } else {
            params.extend(ns_params.into_iter().map(Some));
            params.extend(filter_params.into_iter().map(Some));
            params.push(Some(Box::new(limit)));
            params.push(Some(Box::new(offset)));
            format!(
                "
                        SELECT store.prefix, store.key, store.value, store.created_at, store.updated_at, NULL AS score
                        FROM store
                        WHERE {ns_condition} {extra} {expiry}
                        ORDER BY store.updated_at DESC
                        LIMIT %s
                        OFFSET %s
                    "
            )
        };
        let sql = if refresh_ttl {
            format!(
                "
                        WITH search_results AS (
                            {search_sql}
                        ),
                        updated AS (
                            UPDATE store s
                            SET expires_at = NOW() + (s.ttl_minutes || ' minutes')::interval
                            FROM search_results sr
                            WHERE s.prefix = sr.prefix
                            AND s.key = sr.key
                            AND s.ttl_minutes IS NOT NULL
                        )
                        SELECT sr.prefix, sr.key, sr.value, sr.created_at, sr.updated_at, sr.score
                        FROM search_results sr
                    "
            )
        } else {
            search_sql
        };
        Ok(SearchPlan { idx, sql: numbered(&sql), params, query: if vector { query } else { None },
            post,
        })
    }

    /// The embedding rows of a batch's puts: (prefix, key, field_name, vector).
    async fn put_vectors(&self, puts: &Puts) -> Result<Vec<(String, String, String, Vec<f32>)>, Error> {
        let Some(ix) = &self.index else { return Ok(Vec::new());
        };
        let default_fields = ix.fields.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| vec!["$".into()]);
        let mut requests: Vec<(String, String, String, String)> = Vec::new();
        for ((ns, key), (value, index, _)) in puts {
            let Some(value) = value else { continue };
            let texts = match index {
                IndexSpec::Off => continue,
                IndexSpec::Default => put_texts(value, &default_fields, false),
                IndexSpec::Fields(f) => put_texts(value, f, true),
            };
            let ns_text = ns.join(".");
            for (path, text) in texts {
                requests.push((ns_text.clone(), key.clone(), path, text));
            }
        }
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let vecs = ix.embed.embed_documents(requests.iter().map(|r| r.3.clone()).collect()).await?;
        // `zip(..., strict=False)`: missing vectors drop their rows
        Ok(requests.into_iter().zip(vecs).map(|((p, k, f, _), v)| (p, k, f, v)).collect())
    }
}

/// `_get_batch_GET_ops_queries` + `_batch_get_ops`.
async fn batch_get(c: &PgConn, results: &mut [OpResult], gets: Vec<(usize, Vec<String>, String, bool)>, omit: bool) -> Result<(), Error> {
    let mut groups: IndexMap<Vec<String>, Vec<(usize, String, bool)>> = IndexMap::new();
    for (idx, ns, key, refresh) in gets {
        groups.entry(ns).or_default().push((idx, key, refresh));
    }
    let expiry = if omit { "AND (s.expires_at IS NULL OR s.expires_at > NOW())" } else { "" };
    let sql = numbered(&format!(
        "
                WITH passed_in AS (
                    SELECT unnest(%s::text[]) AS key,
                        unnest(%s::bool[])  AS do_refresh
                ),
                updated AS (
                    UPDATE store s
                    SET expires_at = NOW() + (s.ttl_minutes || ' minutes')::interval
                    FROM passed_in p
                    WHERE s.prefix = %s
                    AND s.key    = p.key
                    AND p.do_refresh = TRUE
                    AND s.ttl_minutes IS NOT NULL
                    {expiry}
                    RETURNING s.key
                )
                SELECT s.key, s.value, s.created_at, s.updated_at
                FROM store s
                JOIN passed_in p ON s.key = p.key
                WHERE s.prefix = %s
                {expiry}
            "
    ));
    for (ns, items) in groups {
        let ns_text = ns.join(".");
        let keys: Vec<String> = items.iter().map(|(_, k, _)| k.clone()).collect();
        let refresh: Vec<bool> = items.iter().map(|(_, _, r)| *r).collect();
        let rows = c.cq(&sql, &[&keys, &refresh, &ns_text, &ns_text]).await.map_err(pg)?;
        let mut by_key: std::collections::HashMap<String, Item> = std::collections::HashMap::new();
        for r in &rows {
            let key: String = r.try_get(0).map_err(pg)?;
            let item = Item {
                namespace: ns.clone(),
                key: key.clone(),
                value: json_value(r.try_get(1).map_err(pg)?)?,
                created_at: iso(r.try_get(2).map_err(pg)?),
                updated_at: iso(r.try_get(3).map_err(pg)?),
            };
            by_key.insert(key, item);
        }
        for (idx, key, _) in items {
            results[idx] = OpResult::Item(by_key.get(&key).cloned());
        }
    }
    Ok(())
}

fn search_item(r: &Row) -> Result<SearchItem, Error> {
    let prefix: String = r.try_get(0).map_err(pg)?;
    // the regular query's `NULL AS score` is text-typed: no score
    let score: Option<f64> = r.try_get::<_, Option<f64>>(5).ok().flatten();
    Ok(SearchItem {
        item: Item {
            namespace: prefix.split('.').map(String::from).collect(),
            key: r.try_get(1).map_err(pg)?,
            value: json_value(r.try_get(2).map_err(pg)?)?,
            created_at: iso(r.try_get(3).map_err(pg)?),
            updated_at: iso(r.try_get(4).map_err(pg)?),
        },
        score,
    })
}

/// `_get_batch_list_namespaces_queries` + `_batch_list_namespaces_ops`.
async fn list_namespaces(
    c: &PgConn,
    conds: &[MatchCondition],
    max_depth: Option<usize>,
    limit: i64,
    offset: i64,
    omit: bool,
) -> Result<Vec<Vec<String>>, Error> {
    let mut query = String::from(
        r"
                SELECT DISTINCT ON (truncated_prefix) truncated_prefix, prefix
                FROM (
                    SELECT
                        prefix,
                        CASE
                            WHEN %s::integer IS NOT NULL THEN
                                (SELECT STRING_AGG(part, '.' ORDER BY idx)
                                 FROM (
                                     SELECT part, ROW_NUMBER() OVER () AS idx
                                     FROM UNNEST(REGEXP_SPLIT_TO_ARRAY(prefix, '\.')) AS part
                                     LIMIT %s::integer
                                 ) subquery
                                )
                            ELSE prefix
                        END AS truncated_prefix
                    FROM store
            ",
    );
    let depth: Option<i32> = max_depth.map(|d| d.min(i32::MAX as usize) as i32);
    let mut params: Vec<Param> = vec![Box::new(depth), Box::new(depth)];
    let mut conditions: Vec<&str> = Vec::new();
    if omit {
        conditions.push("(expires_at IS NULL OR expires_at > NOW())");
    }
    for cond in conds {
        if cond.path.is_empty() {
            continue;
        }
        conditions.push("prefix ~ %s");
        params.push(Box::new(namespace_match_pattern(&cond.path, cond.suffix)));
    }
    if !conditions.is_empty() {
        query.push_str(" WHERE ");
        query.push_str(&conditions.join(" AND "));
    }
    query.push_str(") AS subquery ");
    query.push_str(" ORDER BY truncated_prefix LIMIT %s OFFSET %s");
    params.push(Box::new(limit));
    params.push(Box::new(offset));
    let rows = c.cq(&numbered(&query), &refs(&params)).await.map_err(pg)?;
    rows.iter()
        .map(|r| {
            let p: Option<String> = r.try_get(0).map_err(pg)?;
            Ok(p.unwrap_or_default().split('.').map(String::from).collect())
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PutKind {
    Delete,
    Store,
    Vectors,
}

/// `_prepare_batch_PUT_queries`: deletes, then the upsert, then vectors, as (SQL, parameters).
fn put_statements(puts: Puts, vector_rows: Vec<(String, String, String, Vec<f32>)>) -> Vec<(PutKind, String, Vec<Param>)> {
    let mut out: Vec<(PutKind, String, Vec<Param>)> = Vec::new();
    let mut deletes: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut rows: Vec<(&'static str, Vec<Param>)> = Vec::new();
    for ((ns, key), (value, _, ttl)) in puts {
        match value {
            None => deletes.entry(ns.join(".")).or_default().push(key),
            Some(v) => {
                let mut p: Vec<Param> = vec![Box::new(ns.join(".")), Box::new(key), Box::new(Value::Object(v))];
                let tpl = match ttl {
                    Some(t) => {
                        p.push(Box::new(format!("{} seconds", py_float(t * 60.0))));
                        p.push(Box::new(Some(t)));
                        "(%s, %s, %s::jsonb, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NOW() + %s::text::interval, %s::float8)"
                    }
                    None => {
                        p.push(Box::new(None::<f64>));
                        "(%s, %s, %s::jsonb, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, %s::float8)"
                    }
                };
                rows.push((tpl, p));
            }
        }
    }
    for (prefix, keys) in deletes {
        let marks = vec!["%s"; keys.len()].join(",");
        let mut p: Vec<Param> = vec![Box::new(prefix)];
        p.extend(keys.into_iter().map(|k| Box::new(k) as Param));
        out.push((PutKind::Delete, format!("DELETE FROM store WHERE prefix = %s AND key IN ({marks})"), p));
    }
    // upstream sends one statement; chunk to stay under the 65535-parameter limit
    let mut it = rows.into_iter().peekable();
    while it.peek().is_some() {
        let mut values: Vec<&'static str> = Vec::new();
        let mut params: Vec<Param> = Vec::new();
        for (tpl, p) in it.by_ref().take(10_000) {
            values.push(tpl);
            params.extend(p);
        }
        let sql = format!(
            "
                INSERT INTO store (prefix, key, value, created_at, updated_at, expires_at, ttl_minutes)
                VALUES {}
                ON CONFLICT (prefix, key) DO UPDATE
                SET value = EXCLUDED.value,
                    updated_at = CURRENT_TIMESTAMP,
                    expires_at = EXCLUDED.expires_at,
                    ttl_minutes = EXCLUDED.ttl_minutes
            ",
            values.join(",")
        );
        out.push((PutKind::Store, sql, params));
    }
    for chunk in vector_rows.chunks(15_000) {
        let marks = vec!["(%s, %s, %s, %s::real[], CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"; chunk.len()].join(",");
        let sql = format!(
            "
                    INSERT INTO store_vectors (prefix, key, field_name, embedding, created_at, updated_at)
                    VALUES {marks}
                    ON CONFLICT (prefix, key, field_name) DO UPDATE
                    SET embedding = EXCLUDED.embedding,
                        updated_at = CURRENT_TIMESTAMP
                "
        );
        let p: Vec<Param> = chunk
            .iter()
            .flat_map(|(ns, k, f, v)| {
                [Box::new(ns.clone()) as Param, Box::new(k.clone()), Box::new(f.clone()), Box::new(v.clone())]
            })
            .collect();
        out.push((PutKind::Vectors, sql, p));
    }
    out
}

/// `_batch_put_ops` inside the caller's transaction: each statement in turn, prepared once per
/// connection.
async fn apply_puts(c: &PgConn, puts: Puts, vector_rows: Vec<(String, String, String, Vec<f32>)>) -> Result<(), Error> {
    for (_, sql, p) in put_statements(puts, vector_rows) {
        c.cx(&numbered(&sql), &refs(&p)).await.map_err(pg)?;
    }
    Ok(())
}

/// A batch of puts only, as upstream's pipeline sends it: `BEGIN`, the put statements and
/// `COMMIT` go out together and come back in one round trip (upstream: psycopg pipeline, one
/// implicit transaction ended by its Sync). Nothing depends on an earlier statement's result, so
/// nothing waits between them. The upsert and its vector rows go as one statement; a lone
/// statement goes out alone (its own transaction). A failed
/// statement aborts the transaction, the statements after it fail with it, and the server answers `COMMIT` with a rollback: the first error is the
/// batch's, and nothing of the batch is kept (as upstream, and as [`apply_puts`] with its
/// explicit `ROLLBACK`).
async fn pipelined_puts(c: &PgConn, puts: Puts, vector_rows: Vec<(String, String, String, Vec<f32>)>) -> Result<(), Error> {
    use futures::future::{MaybeDone, maybe_done};
    use std::future::Future;
    use std::pin::Pin;
    type Step<'a> = Pin<Box<dyn Future<Output = Result<(), tokio_postgres::Error>> + Send + 'a>>;
    let mut planned: Vec<(String, Vec<Param>)> = Vec::new();
    let mut stmts = put_statements(puts, vector_rows).into_iter().peekable();
    while let Some((kind, sql, p)) = stmts.next() {
        // an upsert and its vector rows as one statement (a data-modifying CTE): the vector rows'
        // foreign key is checked at the statement's end, after the upsert
        if kind == PutKind::Store && stmts.peek().is_some_and(|n| n.0 == PutKind::Vectors && n.2.len() + p.len() <= 65_535) {
            let (_, vsql, vp) = stmts.next().expect("peeked");
            let mut all = p;
            all.extend(vp);
            planned.push((numbered(&format!("WITH upserted AS ({sql}) {vsql}")), all));
        } else {
            planned.push((numbered(&sql), p));
        }
    }
    if let [(sql, p)] = &planned[..] {
        // one statement is its own transaction (autocommit): atomic and durable alike, without
        // the BEGIN/COMMIT replies (each its own server flush and client wakeup)
        return c.cx(sql, &refs(p)).await.map(|_| ()).map_err(pg);
    }
    // prepared first (cached after a statement's first use): a statement still to prepare would
    // otherwise go out after the COMMIT
    let mut prepared = Vec::with_capacity(planned.len());
    for (sql, p) in &planned {
        prepared.push((c.stmt(sql).await.map_err(pg)?, refs(p)));
    }
    let client: &Client = &c;
    let mut steps: Vec<MaybeDone<Step<'_>>> = Vec::with_capacity(prepared.len() + 2);
    steps.push(maybe_done(Box::pin(client.batch_execute("BEGIN"))));
    for (st, p) in &prepared {
        steps.push(maybe_done(Box::pin(async move { client.execute(st, p).await.map(|_| ()) })));
    }
    steps.push(maybe_done(Box::pin(client.batch_execute("COMMIT"))));
    // one poll each, in order: every request is on the wire before the first reply is awaited
    std::future::poll_fn(|cx| {
        for s in steps.iter_mut() {
            let _ = Pin::new(&mut *s).poll(cx);
        }
        std::task::Poll::Ready(())
    })
    .await;
    let mut first: Option<tokio_postgres::Error> = None;
    for s in steps.iter_mut() {
        let mut s = Pin::new(s);
        s.as_mut().await;
        if let Some(Err(e)) = s.take_output() {
            first.get_or_insert(e);
        }
    }
    match first {
        Some(e) => Err(pg(e)),
        None => Ok(()),
    }
}

/// The texts to embed for one put, with their field names (`path.{i}` when a path yields
/// several). Configured `"$"` is the whole value; op-level paths are always tokenized, so an
/// op-level `"$"` selects a key named `$` (as upstream).
fn put_texts(value: &Map<String, Value>, fields: &[String], op_level: bool) -> Vec<(String, String)> {
    let obj = Value::Object(value.clone());
    let mut out = Vec::new();
    for path in fields {
        let texts = if path == "$" && !op_level { vec![py_json(&obj)] } else { get_text_at_path(&obj, &tokenize_path(path)) };
        let many = texts.len() > 1;
        for (i, t) in texts.into_iter().enumerate() {
            out.push((if many { format!("{path}.{i}") } else { path.clone() }, t));
        }
    }
    out
}

// ------------------------------------------------------------------------------ filters

/// JSON cannot carry inf/nan, so callers bridging from Python pass a non-finite float filter
/// operand as `{"$nonfinite": "inf" | "-inf" | "nan"}`.
fn nonfinite(v: &Value) -> Option<f64> {
    let m = v.as_object().filter(|m| m.len() == 1)?;
    match m.get("$nonfinite")?.as_str()? {
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        "nan" => Some(f64::NAN),
        _ => None,
    }
}

/// `json.dumps(value)` cast to jsonb (non-finite floats dump as `NaN`/`Infinity`, which jsonb
/// rejects, as on upstream).
fn jsonb_param(v: &Value) -> Result<Param, Error> {
    match nonfinite(v) {
        Some(f) => Err(Error::new(
            "PgError",
            format!("22P02|invalid input syntax for type json: Token \"{}\" is invalid.", if f.is_nan() { "NaN" } else { "Infinity" }),
        )),
        None => Ok(Box::new(v.clone())),
    }
}

/// The filter clauses and parameters of one search.
fn filter_conditions(filter: Option<&Map<String, Value>>) -> Result<(Vec<String>, Vec<Param>), Error> {
    let (mut clauses, mut params): (Vec<String>, Vec<Param>) = (Vec::new(), Vec::new());
    for (key, value) in filter.into_iter().flatten() {
        match value {
            Value::Object(ops) if nonfinite(value).is_none() => {
                for (op, v) in ops {
                    let (cond, p) = filter_condition(key, op, v)?;
                    clauses.push(cond.into());
                    params.extend(p);
                }
            }
            _ => {
                // `orjson.dumps(value)` (non-finite floats dump as null)
                clauses.push("value->%s = %s::jsonb".into());
                params.push(Box::new(key.clone()));
                params.push(Box::new(if nonfinite(value).is_some() { Value::Null } else { value.clone() }));
            }
        }
    }
    Ok((clauses, params))
}

/// `_get_filter_condition`: equality on jsonb, ordering on the text of the field against
/// `str(value)`.
fn filter_condition(key: &str, op: &str, value: &Value) -> Result<(&'static str, Vec<Param>), Error> {
    let k: Param = Box::new(key.to_string());
    let text = || -> Param { Box::new(py_str(value)) };
    Ok(match op {
        "$eq" => ("value->%s = %s::jsonb", vec![k, jsonb_param(value)?]),
        "$gt" => ("value->>%s > %s", vec![k, text()]),
        "$gte" => ("value->>%s >= %s", vec![k, text()]),
        "$lt" => ("value->>%s < %s", vec![k, text()]),
        "$lte" => ("value->>%s <= %s", vec![k, text()]),
        "$ne" => ("value->%s != %s::jsonb", vec![k, jsonb_param(value)?]),
        other => return Err(value_error(format!("Unsupported operator: {other}"))),
    })
}

/// `_escape_like_literal`.
pub fn escape_like_literal(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Python `re.escape` (3.7+: only regex-special characters and whitespace).
fn re_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\t' => out.push_str("\\\t"),
            '\n' => out.push_str("\\\n"),
            '\r' => out.push_str("\\\r"),
            '\x0b' => out.push_str("\\\x0b"),
            '\x0c' => out.push_str("\\\x0c"),
            '(' | ')' | '[' | ']' | '{' | '}' | '?' | '*' | '+' | '-' | '|' | '^' | '$' | '\\' | '.' | '&' | '~' | '#' | ' ' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

/// `_namespace_match_pattern`: a POSIX regex over the dot-joined prefix, whole segments.
pub fn namespace_match_pattern(path: &[String], suffix: bool) -> String {
    let body = path.iter().map(|p| {
            if p == "*" { "[^.]+".to_string() } else { re_escape(p)
            }
        }).collect::<Vec<_>>().join(r"\.");
    if suffix { format!(r"(^|\.){body}\Z") } else { format!(r"^{body}(\.|\Z)") }
}

// ------------------------------------------------------------------------------ helpers

/// Python `repr(float)`.
pub fn py_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf" } else { "-inf" }.into();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    // shortest round-trip digits
    let e = format!("{f:e}");
    let (mant, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let sign = if mant.starts_with('-') { "-" } else { "" };
    let digits: String = mant.trim_start_matches('-').replace('.', "");
    if !(-4..16).contains(&exp) {
        let m = if digits.len() > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits };
        format!("{sign}{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    } else if exp >= 0 {
        let e = exp as usize;
        if digits.len() <= e + 1 {
            format!("{sign}{digits}{}.0", "0".repeat(e + 1 - digits.len()))
        } else {
            format!("{sign}{}.{}", &digits[..e + 1], &digits[e + 1..])
        }
    } else {
        format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
    }
}

fn py_str_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn py_repr(v: &Value) -> String {
    if let Some(f) = nonfinite(v) {
        return py_float(f);
    }
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) if n.is_f64() => py_float(n.as_f64().unwrap_or(0.0)),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!("{{{}}}", m.iter().map(|(k, x)| format!("{}: {}", py_str_repr(k), py_repr(x))).collect::<Vec<_>>().join(", ")),
    }
}

/// Python `str(value)` of a JSON value.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

fn json_value(v: Value) -> Result<Map<String, Value>, Error> {
    match v {
        Value::Object(m) => Ok(m),
        _ => Err(Error::new("TypeError", "store value is not a JSON object")),
    }
}

/// A `timestamptz` as ISO 8601 UTC with microseconds.
fn iso(t: SystemTime) -> String {
    let us = t.duration_since(UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
    iso_from_micros(us)
}

impl BaseStore for PostgresStore {
    fn batch<'a>(&'a self, ops: Vec<Op>) -> BoxFuture<'a, Result<Vec<OpResult>, Error>> {
        Box::pin(PostgresStore::batch(self, ops))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_checkpoint::value::BoxFut;
    use quantum_agent_checkpoint::store::base::Embeddings;

    #[test]
    fn helpers_match_python() {
        assert_eq!(py_float(0.1 * 60.0), "6.0");
        assert_eq!(py_float(0.1 * 3.0), "0.30000000000000004");
        assert_eq!(py_float(120.0), "120.0");
        assert_eq!(py_float(1e16), "1e+16");
        assert_eq!(py_float(1.5e-5), "1.5e-05");
        assert_eq!(py_float(0.0001), "0.0001");
        assert_eq!(py_float(3.2), "3.2");
        assert_eq!(py_str(&serde_json::json!(true)), "True");
        assert_eq!(py_str(&serde_json::json!([1, "a"])), "[1, 'a']");
        assert_eq!(escape_like_literal("user_1"), r"user\_1");
        assert_eq!(namespace_match_pattern(&["uid".into(), "*".into(), "alice".into()], false), r"^uid\.[^.]+\.alice(\.|\Z)");
        assert_eq!(namespace_match_pattern(&["alice".into()], true), r"(^|\.)alice\Z");
        assert_eq!(namespace_match_pattern(&["a.b+c".into()], false), r"^a\.b\+c(\.|\Z)");
        assert_eq!(numbered("a %s b %s"), "a $1 b $2");
        let v = VectorOptions { distance_type: None, ann_index_config: serde_json::json!({"kind": "ivfflat", "nlist": 7}).as_object().cloned() };
        assert_eq!(v.index_params().unwrap().1.get("lists"), Some(&7));
        assert_eq!(v.vector_type_ops().unwrap(), "vector_cosine_ops");
    }

    struct Fake;
    impl Embeddings for Fake {
        fn embed_documents(&self, texts: Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>> {
            Box::pin(async move { Ok(texts.iter().map(|t| {
                        vec![t.len() as f32, t.chars().filter(|c| *c == 'a').count() as f32, 1.0]
                    }).collect()) })
        }
        fn embed_query(&self, text: String) -> BoxFut<Result<Vec<f32>, Error>> {
            Box::pin(async move { Ok(vec![text.len() as f32, 0.0, 1.0]) })
        }
    }

    fn ns(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    /// The tests below share one database (they recreate its tables): one at a time.
    static PG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Needs a pgvector database: set `LG_STORE_PG_URI`, otherwise skipped.
    #[tokio::test]
    async fn roundtrip_against_postgres() {
        let Ok(uri) = std::env::var("LG_STORE_PG_URI") else {
            eprintln!("LG_STORE_PG_URI not set: skipped");
            return;
        };
        let _one = PG.lock().await;
        let ix = IndexConfig { dims: 3, embed: Arc::new(Fake), fields: Some(vec!["t".into()]), text_fields: None };
        let s = PostgresStore::connect(&uri, 2, Some(ix), VectorOptions::default(), Some(TtlConfig::default())).await.unwrap();
        let c = s.inner.conn().await.unwrap();
        c.batch_execute("DROP TABLE IF EXISTS store_vectors, store, store_migrations, vector_migrations").await.unwrap();
        drop(c);
        s.setup(None).await.unwrap();
        s.setup(None).await.unwrap();
        let put = |k: &str, t: &str, ttl: Option<f64>| Op::Put {
            namespace: ns(&["d", "x"]),
            key: k.into(),
            value: serde_json::json!({"t": t, "n": t.len()}).as_object().cloned(),
            index: IndexSpec::Default,
            ttl,
        };
        s.batch(vec![put("1", "aaaa", None), put("2", "bb", Some(-1.0))]).await.unwrap();
        let r = s
            .batch(vec![
                Op::Get { namespace: ns(&["d", "x"]), key: "1".into(), refresh_ttl: true },
                Op::Search { namespace_prefix: ns(&["d"]), filter: None, limit: 10, offset: 0, query: Some("aaaa".into()), refresh_ttl: false },
                Op::Search {
                    namespace_prefix: ns(&["d"]),
                    filter: serde_json::json!({"n": {"$gt": 3}}).as_object().cloned(),
                    limit: 10,
                    offset: 0,
                    query: None,
                    refresh_ttl: true,
                },
                Op::ListNamespaces { match_conditions: vec![MatchCondition { suffix: true, path: ns(&["*"]) }], max_depth: Some(1), limit: 100, offset: 0 },
            ])
            .await
            .unwrap();
        let OpResult::Item(Some(i)) = &r[0] else { panic!("{r:?}") };
        assert_eq!(i.value["t"], "aaaa");
        let OpResult::Items(found) = &r[1] else { panic!() };
        assert_eq!(found[0].item.key, "1");
        assert!((found[0].score.unwrap() - 1.0).abs() < 1e-6);
        let OpResult::Items(found) = &r[2] else { panic!() };
        assert_eq!(found.iter().map(|x| x.item.key.as_str()).collect::<Vec<_>>(), vec!["1"]);
        assert_eq!(r[3], OpResult::Namespaces(vec![ns(&["d"])]));
        assert_eq!(s.sweep_ttl().await.unwrap(), 1);
    }

    /// Embeds "bad" with the wrong dimension count: its vector insert fails in the database.
    struct BadDims;
    impl Embeddings for BadDims {
        fn embed_documents(&self, texts: Vec<String>) -> BoxFut<Result<Vec<Vec<f32>>, Error>> {
            Box::pin(async move { Ok(texts.iter().map(|t| if t == "bad" { vec![1.0; 5] } else { vec![1.0, 2.0, 3.0] }).collect()) })
        }
        fn embed_query(&self, _text: String) -> BoxFut<Result<Vec<f32>, Error>> {
            Box::pin(async move { Ok(vec![1.0, 2.0, 3.0]) })
        }
    }

    /// A puts-only batch goes out pipelined (BEGIN, statements, COMMIT in one flight): its rows
    /// land in one transaction, deletes run before upserts, and a failing statement keeps
    /// nothing of the batch, reports the database's error and leaves the connection usable.
    #[tokio::test]
    async fn pipelined_puts_against_postgres() {
        let Ok(uri) = std::env::var("LG_STORE_PG_URI") else {
            eprintln!("LG_STORE_PG_URI not set: skipped");
            return;
        };
        let _one = PG.lock().await;
        let ix = IndexConfig { dims: 3, embed: Arc::new(BadDims), fields: Some(vec!["t".into()]), text_fields: None };
        let s = PostgresStore::connect(&uri, 1, Some(ix), VectorOptions::default(), None).await.unwrap();
        let c = s.inner.conn().await.unwrap();
        c.batch_execute("DROP TABLE IF EXISTS store_vectors, store, store_migrations, vector_migrations").await.unwrap();
        drop(c);
        s.setup(None).await.unwrap();
        let put = |k: &str, t: Option<&str>| Op::Put {
            namespace: ns(&["p"]),
            key: k.into(),
            value: t.map(|t| serde_json::json!({"t": t}).as_object().cloned().unwrap()),
            index: IndexSpec::Default,
            ttl: None,
        };
        s.batch(vec![put("1", Some("one")), put("2", Some("two"))]).await.unwrap();
        let xids = |sql: &'static str| {
            let s = &s;
            async move {
                let c = s.inner.conn().await.unwrap();
                c.query(sql, &[]).await.unwrap().iter().map(|r| r.get::<_, String>(0)).collect::<Vec<String>>()
            }
        };
        // one transaction: the store rows and the vector rows share their xmin
        let mut all = xids("SELECT xmin::text FROM store UNION ALL SELECT xmin::text FROM store_vectors").await;
        assert_eq!(all.len(), 4);
        all.dedup();
        assert_eq!(all.len(), 1, "{all:?}");
        // a delete and a put in one batch
        s.batch(vec![put("1", None), put("3", Some("three"))]).await.unwrap();
        assert_eq!(xids("SELECT key FROM store ORDER BY key").await, vec!["2", "3"]);
        // the vector rows fail (wrong dimensions) in the statement that upserts their items: neither is kept
        let err = s.batch(vec![put("4", Some("four")), put("5", Some("bad"))]).await.unwrap_err();
        assert!(format!("{err:?}").contains("expected 3 dimensions"), "{err:?}");
        assert_eq!(xids("SELECT key FROM store ORDER BY key").await, vec!["2", "3"]);
        // the connection is out of the failed transaction
        s.batch(vec![put("6", Some("six"))]).await.unwrap();
        assert_eq!(xids("SELECT key FROM store ORDER BY key").await, vec!["2", "3", "6"]);
        // one statement (no index, no vector rows): sent alone, its own transaction
        s.batch(vec![Op::Put { namespace: ns(&["p"]), key: "7".into(), value: serde_json::json!({"t": "x"}).as_object().cloned(), index: IndexSpec::Off, ttl: None }])
            .await
            .unwrap();
        assert_eq!(xids("SELECT key FROM store_vectors ORDER BY key").await, vec!["2", "3", "6"]);
        assert_eq!(xids("SELECT key FROM store ORDER BY key").await, vec!["2", "3", "6", "7"]);
        // a failing lone statement reports the error and keeps nothing
        let bad = Op::Put { namespace: ns(&["p"]), key: "8".into(), value: serde_json::json!({"t": "x"}).as_object().cloned(), index: IndexSpec::Off, ttl: Some(f64::NAN) };
        assert!(s.batch(vec![bad]).await.is_err());
        assert_eq!(xids("SELECT key FROM store ORDER BY key").await, vec!["2", "3", "6", "7"]);
        let r = s.batch(vec![Op::Get { namespace: ns(&["p"]), key: "6".into(), refresh_ttl: false }]).await.unwrap();
        assert!(matches!(&r[0], OpResult::Item(Some(i)) if i.value["t"] == "six"));
    }

    /// `{"$enc": json text}`: a reversible at-rest form for the codec test.
    struct Wrap;
    impl StoreValueCodec for Wrap {
        fn encode(
            &self,
            _ns: &[String],
            _key: &str,
            v: Map<String, Value>,
        ) -> Result<Map<String, Value>, String> {
            Ok(
                serde_json::json!({"$enc": serde_json::to_string(&v).map_err(|e| e.to_string())?})
                    .as_object()
                    .cloned()
                    .unwrap(),
            )
        }
        fn decode(
            &self,
            _ns: &[String],
            _key: &str,
            v: Map<String, Value>,
        ) -> Result<Map<String, Value>, String> {
            let t = v.get("$enc").and_then(Value::as_str).ok_or("not encoded")?;
            serde_json::from_str(t).map_err(|e| e.to_string())
        }
    }

    /// S4: index and filters see the plaintext; the row holds the encoded value; reads decode.
    #[tokio::test]
    async fn value_codec_against_postgres() {
        let Ok(uri) = std::env::var("LG_STORE_PG_URI") else {
            eprintln!("LG_STORE_PG_URI not set: skipped");
            return;
        };
        let _one = PG.lock().await;
        let ix = || IndexConfig {
            dims: 3,
            embed: Arc::new(Fake),
            fields: Some(vec!["t".into()]),
            text_fields: None,
        };
        let s = PostgresStore::connect(
            &uri,
            1,
            Some(ix()),
            VectorOptions::default(),
            Some(TtlConfig::default()),
        )
        .await
        .unwrap()
        .with_value_codec(Arc::new(Wrap));
        let c = s.inner.conn().await.unwrap();
        c.batch_execute(
            "DROP TABLE IF EXISTS store_vectors, store, store_migrations, vector_migrations",
        )
        .await
        .unwrap();
        drop(c);
        s.setup(None).await.unwrap();
        let put = |k: &str, t: &str| Op::Put {
            namespace: ns(&["c", "x"]),
            key: k.into(),
            value: serde_json::json!({"t": t, "n": t.len()})
                .as_object()
                .cloned(),
            index: IndexSpec::Default,
            ttl: None,
        };
        // one batch each: distinct `updated_at` (one transaction shares `NOW()`)
        for (k, t) in [("1", "aaaa"), ("2", "bb"), ("3", "ccccc")] {
            s.batch(vec![put(k, t)]).await.unwrap();
        }
        let c = s.inner.conn().await.unwrap();
        let raw: serde_json::Value = c
            .query_one("SELECT value FROM store WHERE key = '1'", &[])
            .await
            .unwrap()
            .get(0);
        drop(c);
        assert!(raw.get("$enc").is_some(), "{raw}");
        let search = |filter: Value, limit: i64, offset: i64, query: Option<&str>| Op::Search {
            namespace_prefix: ns(&["c"]),
            filter: filter.as_object().cloned(),
            limit,
            offset,
            query: query.map(String::from),
            refresh_ttl: true,
        };
        let r = s
            .batch(vec![
                Op::Get {
                    namespace: ns(&["c", "x"]),
                    key: "1".into(),
                    refresh_ttl: true,
                },
                search(serde_json::json!({"n": {"$gt": 2}}), 10, 0, None),
                search(serde_json::json!({"n": {"$gt": 2}}), 1, 1, None),
                search(Value::Null, 10, 0, Some("aaaa")),
                search(serde_json::json!({"t": "bb"}), 10, 0, Some("aaaa")),
            ])
            .await
            .unwrap();
        let OpResult::Item(Some(i)) = &r[0] else {
            panic!("{r:?}")
        };
        assert_eq!(
            i.value,
            serde_json::json!({"t": "aaaa", "n": 4})
                .as_object()
                .cloned()
                .unwrap()
        );
        let keys = |o: &OpResult| match o {
            OpResult::Items(v) => v.iter().map(|x| x.item.key.clone()).collect::<Vec<_>>(),
            _ => panic!(),
        };
        // newest first, as without a codec
        assert_eq!(keys(&r[1]), vec!["3", "1"]);
        assert_eq!(keys(&r[2]), vec!["1"]);
        let OpResult::Items(v) = &r[3] else { panic!() };
        assert_eq!(v[0].item.key, "1");
        assert!(
            (v[0].score.unwrap() - 1.0).abs() < 1e-6,
            "embedded the plaintext"
        );
        assert_eq!(keys(&r[4]), vec!["2"]);
    }
}
