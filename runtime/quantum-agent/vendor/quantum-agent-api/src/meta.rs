//! Where the server keeps assistants, threads, runs and crons.
//!
//! [`MetaStore`] is the persistence boundary: [`InMemoryMeta`] for development and tests, and
//! `PgMeta` (feature `postgres`, [`crate::pg`]) for deployments. Checkpoints live in the
//! engine's checkpointer, long-term memory in its store. Search, filtering and sorting happen in
//! the API layer over `*_list` results, so a backend only needs keyed storage (runs are listed
//! per thread, through an index in SQL).

use std::sync::Mutex;

use async_trait::async_trait;
use indexmap::IndexMap;

use serde_json::{Map, Value};

use crate::model::{Assistant, AssistantVersion, Cron, Run, Thread, contains};

/// A connection pool's gauges (`/metrics`, the reference's `lg_api_pg_pool_*`).
#[derive(Clone, Copy, Debug, Default)]
pub struct PoolStatus {
    pub max: usize,
    pub size: usize,
    pub available: usize,
    /// Requests waiting for a connection.
    pub waiting: usize,
}

/// A thread search (`/threads/search`, `/threads/count`): request filters, the custom-auth
/// filter, order and page.
#[derive(Clone, Debug, Default)]
pub struct ThreadQuery {
    /// `metadata @> …`.
    pub metadata: Option<Value>,
    /// `values @> …`.
    pub values: Option<Value>,
    pub status: Option<String>,
    pub ids: Option<Vec<String>>,
    /// Custom-auth filter over `metadata` (`$eq`, `$contains`, `$or`, `$and`).
    pub auth: Option<Map<String, Value>>,
    pub sort_by: String,
    pub desc: bool,
    pub limit: usize,
    pub offset: usize,
}

impl ThreadQuery {
    pub fn matches(&self, t: &Thread) -> bool {
        self.metadata
            .as_ref()
            .is_none_or(|m| contains(&Value::Object(t.metadata.clone()), m))
            && self
                .values
                .as_ref()
                .is_none_or(|v| t.values.as_ref().is_some_and(|tv| contains(tv, v)))
            && self
                .status
                .as_deref()
                .is_none_or(|s| t.status.as_str() == s)
            && self
                .ids
                .as_ref()
                .is_none_or(|ids| ids.contains(&t.thread_id))
            && crate::auth::passes(&t.metadata, self.auth.as_ref())
    }
}

/// An assistant search (`/assistants/search`, `/assistants/count`).
#[derive(Clone, Debug, Default)]
pub struct AssistantQuery {
    pub metadata: Option<Value>,
    pub graph_id: Option<String>,
    /// Case-insensitive substring of the name.
    pub name: Option<String>,
    pub auth: Option<Map<String, Value>>,
    pub sort_by: String,
    pub desc: bool,
    pub limit: usize,
    pub offset: usize,
}

impl AssistantQuery {
    pub fn matches(&self, a: &Assistant) -> bool {
        self.metadata
            .as_ref()
            .is_none_or(|m| contains(&Value::Object(a.metadata.clone()), m))
            && self.graph_id.as_deref().is_none_or(|g| a.graph_id == g)
            && self
                .name
                .as_deref()
                .is_none_or(|n| a.name.to_lowercase().contains(&n.to_lowercase()))
            && crate::auth::passes(&a.metadata, self.auth.as_ref())
    }
}

pub(crate) fn page_of<T>(rows: Vec<T>, offset: usize, limit: usize) -> (Vec<T>, bool) {
    let more = rows.len() > offset.saturating_add(limit);
    (rows.into_iter().skip(offset).take(limit).collect(), more)
}

/// Sort records by a JSON field of their API shape, stable.
pub(crate) fn sort_by_field<T>(rows: &mut [T], json: impl Fn(&T) -> Value, by: &str, desc: bool) {
    rows.sort_by(|a, b| {
        let (a, b) = (json(a), json(b));
        let o = crate::api::cmp_json(
            a.get(by).unwrap_or(&Value::Null),
            b.get(by).unwrap_or(&Value::Null),
        );
        if desc { o.reverse() } else { o }
    });
}

/// The outcome of trying to start a pending run.
#[derive(Debug)]
pub enum Claim {
    /// Now `running`, owned by the claimer.
    Claimed(Box<Run>),
    /// Another run is executing (or queued first) on its thread.
    Busy,
    /// No longer pending (cancelled, deleted, taken).
    Gone,
}

/// A mutation applied atomically to one stored record.
pub type Modify<'a, T> = &'a mut (dyn FnMut(&mut T) + Send);

/// Apply a change to a run if it is still the caller's (`false`: it is not; nothing is written).
pub type ModifyIf<'a, T> = &'a mut (dyn FnMut(&mut T) -> bool + Send);

/// Whether the caller may see a record (a custom-auth filter).
pub type Visible<'a, T> = &'a (dyn Fn(&T) -> bool + Send + Sync);

/// The outcome of [`MetaStore::assistant_set_latest`].
#[derive(Debug)]
pub enum SetLatest {
    /// The assistant with the version as its current one.
    Set(Box<Assistant>),
    NoAssistant,
    NoVersion,
}

/// A failed call on the backend (Postgres unreachable, restarted, a query failing). Callers
/// answer 500 on API paths and retry in background work; `transient` errors (a closed or
/// refused connection, a server shutting down, a serialization failure) are the ones the
/// reference retries (`RETRIABLE_EXCEPTIONS`) and requeues runs on.
#[derive(Debug, Clone)]
pub struct DbError {
    pub message: String,
    pub transient: bool,
    /// No connection to be had within the pool's wait (upstream's `OVERLOADED_EXCEPTIONS`:
    /// psycopg_pool's `PoolTimeout`/`TooManyRequests`, psycopg's `ConnectionTimeout`), answered
    /// 503 on API paths.
    pub overloaded: bool,
    /// What the reference's Postgres runtime answers (the 500's `detail`) when this operation
    /// fails: its core's error for the operation, e.g. `failed to get thread <id> from database`
    /// in captured reference responses. `None`: an unhandled exception there, answered with
    /// Starlette's plain-text 500.
    pub detail: Option<String>,
}

impl DbError {
    pub fn new(message: impl Into<String>, transient: bool) -> Self {
        DbError {
            message: message.into(),
            transient,
            overloaded: false,
            detail: None,
        }
    }

    /// A pool timeout: transient, and 503 on API paths.
    pub fn overloaded(message: impl Into<String>) -> Self {
        DbError {
            message: message.into(),
            transient: true,
            overloaded: true,
            detail: None,
        }
    }

    /// The reference's answer for the operation that failed, unless the step inside it that
    /// failed has its own (the reference names the step that failed).
    pub fn during(mut self, detail: impl FnOnce() -> String) -> Self {
        self.detail.get_or_insert_with(detail);
        self
    }
}

/// [`DbError::during`] on a result.
pub trait During<T> {
    fn during(self, detail: impl FnOnce() -> String) -> DbResult<T>;
}

impl<T> During<T> for DbResult<T> {
    fn during(self, detail: impl FnOnce() -> String) -> DbResult<T> {
        self.map_err(|e| e.during(detail))
    }
}

/// A checkpointer or store failure: transient as [`quantum_agent::checkpoint::base::is_transient`]
/// says; overloaded with no pool connection in time (the checkpointer's pool reports
/// tokio-postgres's timeout, the store psycopg_pool's `PoolTimeout` message).
impl From<quantum_agent::checkpoint::value::Error> for DbError {
    fn from(f: quantum_agent::checkpoint::value::Error) -> Self {
        let m = f.str_py();
        let message = format!("{}: {m}", f.kind());
        if m.contains("timeout waiting for server")
            || m.contains("couldn't get a connection after the pool timeout")
        {
            return DbError::overloaded(message);
        }
        DbError::new(message, quantum_agent::checkpoint::base::is_transient(&f))
    }
}

impl From<quantum_agent::errors::Fail> for DbError {
    fn from(f: quantum_agent::errors::Fail) -> Self {
        DbError::from(quantum_agent::checkpoint::value::Error::new(
            f.kind(),
            f.str_py(),
        ))
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DbError {}

impl From<DbError> for crate::error::ApiError {
    fn from(e: DbError) -> Self {
        tracing::error!(error = %e.message, transient = e.transient, overloaded = e.overloaded, "database error");
        // as upstream's handlers: `OVERLOADED_EXCEPTIONS` 503 (`errors.overloaded_error_handler`),
        // any other database error (a lost or refused connection included) 500: its core's error
        // for the operation as the `detail` (`grpc/ops._handle_grpc_error`), else Starlette's
        // plain-text 500
        let a = if e.overloaded {
            crate::error::ApiError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "Service Unavailable",
            )
        } else {
            match e.detail {
                Some(d) => crate::error::ApiError::internal(d),
                None => crate::error::ApiError::unhandled(),
            }
        };
        crate::error::ApiError { db: true, ..a }
    }
}

pub type DbResult<T> = Result<T, DbError>;

/// A finished run's webhook call, stored with the run's result ([`MetaStore::run_finish`]) on a
/// shared database: if the instance that finished the run dies before making the call, another
/// one takes it over once its lease ran out ([`MetaStore::take_webhooks`]) and makes it.
pub struct WebhookCall<'a> {
    /// The instance making the call, and how long the others leave it to it.
    pub owner: &'a str,
    pub lease_secs: f64,
    /// The call's body, from the run as recorded (`None`: its record is gone).
    pub body: &'a (dyn Fn(Option<&Run>) -> Value + Send + Sync),
}

/// Persistence of the server's own records. Every call can fail ([`DbError`]); the in-memory
/// backend never does.
#[async_trait]
pub trait MetaStore: Send + Sync {
    /// Whether this is the Postgres runtime (the reference's Postgres runtime; otherwise the
    /// in-memory one): decides behaviours the two upstream runtimes differ in, e.g.
    /// `threads.prune(strategy="keep_latest")`, which only the Postgres runtime supports.
    fn is_postgres_runtime(&self) -> bool {
        false
    }

    /// The backend is reachable (`/ok?check_db=1`).
    async fn ping(&self) -> Result<(), String> {
        Ok(())
    }

    /// The backend's connection pool (`/metrics` gauges `lg_api_pg_pool_*`). All zeros when
    /// there is none (the in-memory backend).
    fn pool_status(&self) -> PoolStatus {
        PoolStatus::default()
    }

    /// An assistant's record (its versions are not read).
    async fn assistant_get(&self, id: &str) -> DbResult<Option<Assistant>>;
    /// Store a new assistant with its versions, oldest first: a created assistant's is its
    /// current one ([`Assistant::current_version`]), a restored one's every saved version.
    async fn assistant_create(&self, a: Assistant, versions: Vec<AssistantVersion>)
    -> DbResult<()>;
    /// Apply `f` to the stored assistant and store the result as its new version, one past the
    /// highest stored, updated now: the updated record; `None` (nothing written) when the
    /// assistant does not exist or `f` returns `false`.
    async fn assistant_update(
        &self,
        id: &str,
        f: ModifyIf<'_, Assistant>,
    ) -> DbResult<Option<Assistant>>;
    /// The versions of an assistant, newest first; `None` when it does not exist or is not
    /// `visible`.
    async fn assistant_versions(
        &self,
        id: &str,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<Option<Vec<AssistantVersion>>>;
    /// Make one of an assistant's versions its current one ([`Assistant::set_latest`]).
    async fn assistant_set_latest(
        &self,
        id: &str,
        version: i64,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<SetLatest>;
    /// Delete an assistant with its versions.
    async fn assistant_delete(&self, id: &str) -> DbResult<bool>;
    /// Every assistant's record in insertion order.
    async fn assistant_list(&self) -> DbResult<Vec<Assistant>>;

    async fn thread_get(&self, id: &str) -> DbResult<Option<Thread>>;
    /// Read binding metadata without fetching or deserializing cached state values.
    /// Custom stores opt in; an unbounded thread_get is not a projection fallback.
    async fn thread_metadata(&self, _id: &str) -> DbResult<Option<Map<String, Value>>> {
        Err(DbError::new(
            "metadata-only thread reads are not supported by this store",
            false,
        ))
    }
    /// An assistant and a thread in one read (one statement on Postgres).
    async fn assistant_and_thread(
        &self,
        assistant_id: &str,
        thread_id: &str,
    ) -> DbResult<(Option<Assistant>, Option<Thread>)> {
        Ok((
            self.assistant_get(assistant_id).await?,
            self.thread_get(thread_id).await?,
        ))
    }
    async fn thread_put(&self, t: Thread) -> DbResult<()>;
    /// Store a new thread unless one with its id exists; `false` when the id was taken (one
    /// statement on Postgres, as upstream's `INSERT … ON CONFLICT DO NOTHING`).
    async fn thread_insert_new(&self, t: Thread) -> DbResult<bool> {
        if self.thread_get(&t.thread_id).await?.is_some() {
            return Ok(false);
        }
        self.thread_put(t).await?;
        Ok(true)
    }
    /// Apply `f` to the stored thread; the updated record, or `None` if it does not exist.
    async fn thread_modify(&self, id: &str, f: Modify<'_, Thread>) -> DbResult<Option<Thread>>;
    async fn thread_delete(&self, id: &str) -> DbResult<bool>;
    /// Store `t`, a new copy of thread `source`, and copy `source`'s checkpoints to it, in one
    /// transaction as upstream's Postgres runtime does, when this store also holds `saver`'s
    /// checkpoints; `false` (nothing written) when it does not.
    async fn thread_copy_with_checkpoints(
        &self,
        _saver: &quantum_agent::checkpoint::base::Saver,
        _source: &str,
        _t: Thread,
    ) -> DbResult<bool> {
        Ok(false)
    }
    /// Delete thread `id` with its runs and its checkpoints in one transaction, as upstream's
    /// Postgres runtime does, when this store also holds `saver`'s checkpoints: the ids of the
    /// runs deleted; `None` (nothing deleted) when it does not.
    async fn thread_delete_with_checkpoints(
        &self,
        _saver: &quantum_agent::checkpoint::base::Saver,
        _id: &str,
    ) -> DbResult<Option<Vec<String>>> {
        Ok(None)
    }
    /// Every thread in insertion order.
    async fn thread_list(&self) -> DbResult<Vec<Thread>>;
    /// The ids of every thread in insertion order, without copying the records (the dev state
    /// save walks threads one at a time).
    async fn thread_ids(&self) -> DbResult<Vec<String>> {
        Ok(self
            .thread_list()
            .await?
            .into_iter()
            .map(|t| t.thread_id)
            .collect())
    }

    async fn run_get(&self, run_id: &str) -> DbResult<Option<Run>>;
    async fn run_put(&self, r: Run) -> DbResult<()>;
    async fn run_modify(&self, run_id: &str, f: Modify<'_, Run>) -> DbResult<Option<Run>>;
    async fn run_delete(&self, run_id: &str) -> DbResult<bool>;
    /// Delete run `run_id` of thread `thread_id` with the checkpoints it wrote on any thread (and
    /// their writes) in one transaction, as upstream's `Runs.delete`, when this store also holds
    /// `saver`'s checkpoints; `false` (nothing deleted) when it does not.
    async fn run_delete_with_checkpoints(
        &self,
        _saver: &quantum_agent::checkpoint::base::Saver,
        _thread_id: &str,
        _run_id: &str,
    ) -> DbResult<bool> {
        Ok(false)
    }
    /// Runs of a thread in creation order.
    async fn run_list(&self, thread_id: &str) -> DbResult<Vec<Run>>;
    /// Run `run_id` if it is one of thread `thread_id`'s.
    async fn run_of_thread(&self, thread_id: &str, run_id: &str) -> DbResult<Option<Run>> {
        Ok(self
            .run_get(run_id)
            .await?
            .filter(|r| r.thread_id == thread_id))
    }
    /// A thread's runs in creation order; `None` when the thread does not exist (one statement
    /// on Postgres).
    async fn thread_runs(&self, thread_id: &str) -> DbResult<Option<Vec<Run>>> {
        if self.thread_get(thread_id).await?.is_none() {
            return Ok(None);
        }
        Ok(Some(self.run_list(thread_id).await?))
    }
    /// Runs still pending or running (recovery after a restart).
    async fn run_list_active(&self) -> DbResult<Vec<Run>>;
    /// An assistant's runs still pending or running, on threads that exist (as the reference
    /// finds them to cancel when the assistant is deleted).
    async fn assistant_runs_in_flight(&self, assistant_id: &str) -> DbResult<Vec<Run>> {
        Ok(self
            .run_list_active()
            .await?
            .into_iter()
            .filter(|r| r.assistant_id == assistant_id)
            .collect())
    }

    async fn cron_get(&self, id: &str) -> DbResult<Option<Cron>>;
    async fn cron_put(&self, c: Cron) -> DbResult<()>;
    async fn cron_modify(&self, id: &str, f: Modify<'_, Cron>) -> DbResult<Option<Cron>>;
    async fn cron_delete(&self, id: &str) -> DbResult<bool>;
    /// Every cron in insertion order.
    async fn cron_list(&self) -> DbResult<Vec<Cron>>;

    /// One page of matching threads in order, and whether more match after it.
    async fn thread_search(&self, q: &ThreadQuery) -> DbResult<(Vec<Thread>, bool)> {
        let mut rows: Vec<Thread> = self
            .thread_list()
            .await?
            .into_iter()
            .filter(|t| q.matches(t))
            .collect();
        sort_by_field(&mut rows, Thread::to_json, &q.sort_by, q.desc);
        Ok(page_of(rows, q.offset, q.limit))
    }

    async fn thread_count(&self, q: &ThreadQuery) -> DbResult<usize> {
        Ok(self
            .thread_list()
            .await?
            .iter()
            .filter(|t| q.matches(t))
            .count())
    }

    /// One page of matching assistants in order, and whether more match after it.
    async fn assistant_search(&self, q: &AssistantQuery) -> DbResult<(Vec<Assistant>, bool)> {
        let mut rows: Vec<Assistant> = self
            .assistant_list()
            .await?
            .into_iter()
            .filter(|a| q.matches(a))
            .collect();
        sort_by_field(&mut rows, Assistant::to_json, &q.sort_by, q.desc);
        Ok(page_of(rows, q.offset, q.limit))
    }

    async fn assistant_count(&self, q: &AssistantQuery) -> DbResult<usize> {
        Ok(self
            .assistant_list()
            .await?
            .iter()
            .filter(|a| q.matches(a))
            .count())
    }

    /// Threads whose `metadata.assistant_id` is `assistant_id` (`delete_threads=true`).
    async fn threads_of_assistant(&self, assistant_id: &str) -> DbResult<Vec<Thread>> {
        Ok(self
            .thread_list()
            .await?
            .into_iter()
            .filter(|t| {
                t.metadata.get("assistant_id").and_then(Value::as_str) == Some(assistant_id)
            })
            .collect())
    }

    /// Start a pending run: `running`, owned by `owner` with a lease, and its thread `busy`.
    /// Single-process backends only flip the statuses (the run manager serializes runs per
    /// thread); shared ones also check that no other run executes on the thread or was queued
    /// before it, and write both in one transaction.
    async fn run_claim(&self, run: &Run, owner: &str, lease_secs: f64) -> DbResult<Claim> {
        let _ = (owner, lease_secs);
        let mut ok = false;
        let r = self
            .run_modify(&run.run_id, &mut |r: &mut Run| {
                if r.status == crate::model::RunStatus::Pending {
                    r.status = crate::model::RunStatus::Running;
                    ok = true;
                }
            })
            .await?;
        Ok(match r {
            Some(r) if ok => {
                self.thread_modify(&r.thread_id, &mut |t: &mut Thread| {
                    t.status = crate::model::ThreadStatus::Busy
                })
                .await?;
                Claim::Claimed(Box::new(r))
            }
            _ => Claim::Gone,
        })
    }

    /// Store a new run and apply `ft` to its thread: with `only_new` as [`Self::run_insert_new`]
    /// (`false` when the id was taken: nothing written), else as [`Self::run_put_owned`] with an
    /// owner or [`Self::run_put`] without. Shared backends write both in one transaction (one
    /// commit on the request's path instead of two).
    async fn run_create(
        &self,
        r: Run,
        owner: Option<(&str, f64)>,
        only_new: bool,
        ft: Modify<'_, Thread>,
    ) -> DbResult<bool> {
        let thread_id = r.thread_id.clone();
        if only_new {
            if !self.run_insert_new(r, owner).await? {
                return Ok(false);
            }
        } else {
            match owner {
                Some((o, l)) => self.run_put_owned(r, o, l).await?,
                None => self.run_put(r).await?,
            }
        }
        self.thread_modify(&thread_id, ft).await?;
        Ok(true)
    }

    /// Record a finished attempt: `ft` on its thread, then `fr` on the run — or the run deleted
    /// (`delete`: rolled back) — if `fr` finds the run still the attempt's (`fr` returns `false`
    /// otherwise and nothing is written: `None`). `Some(None)`: the run is gone (the thread is
    /// written). The thread first, so a client that sees the run finished sees its thread
    /// updated; shared backends write both, and the run's `webhook` call, in one transaction
    /// (the thread's row locked first, as the claim). A single process makes its runs' calls
    /// itself: this default stores none.
    async fn run_finish(
        &self,
        thread_id: &str,
        run_id: &str,
        ft: Modify<'_, Thread>,
        fr: ModifyIf<'_, Run>,
        delete: bool,
        webhook: Option<&WebhookCall<'_>>,
    ) -> DbResult<Option<Option<Run>>> {
        let _ = webhook;
        if let Some(mut r) = self.run_get(run_id).await?
            && !fr(&mut r)
        {
            return Ok(None);
        }
        self.thread_modify(thread_id, ft).await?;
        if delete {
            self.run_delete(run_id).await?;
            return Ok(Some(None));
        }
        // atomically with the check: taken over since the check above, the run stays the other
        // attempt's
        let mut mine = true;
        let r = self
            .run_modify(run_id, &mut |r: &mut Run| mine = fr(r))
            .await?;
        Ok(mine.then_some(r))
    }

    /// Take over the stored webhook calls whose maker stopped renewing their lease (it died
    /// before making them; at most `limit`, oldest first), owned by `owner` for `lease_secs`:
    /// (run id, body).
    async fn take_webhooks(
        &self,
        owner: &str,
        lease_secs: f64,
        limit: i64,
    ) -> DbResult<Vec<(String, Value)>> {
        let _ = (owner, lease_secs, limit);
        Ok(Vec::new())
    }

    /// Extend `owner`'s leases on the webhook calls it is still making.
    async fn renew_webhooks(
        &self,
        owner: &str,
        run_ids: &[String],
        lease_secs: f64,
    ) -> DbResult<()> {
        let _ = (owner, run_ids, lease_secs);
        Ok(())
    }

    /// Drop a run's stored webhook call: it was made (or given up after its retries).
    async fn webhook_done(&self, run_id: &str) -> DbResult<()> {
        let _ = run_id;
        Ok(())
    }

    /// Store a new run unless one with its id exists (atomically: two concurrent inserts of one id
    /// store it once); with `owner`, owned by it with a lease of `lease_secs`. `false` when the id
    /// was taken.
    async fn run_insert_new(&self, r: Run, owner: Option<(&str, f64)>) -> DbResult<bool>;

    /// Store a new run owned by `owner` (its lease starts now).
    async fn run_put_owned(&self, r: Run, owner: &str, lease_secs: f64) -> DbResult<()> {
        let _ = (owner, lease_secs);
        self.run_put(r).await
    }

    /// Extend `owner`'s leases on these runs, those past half their term (a run shorter than
    /// that is never renewed).
    async fn renew_leases(&self, owner: &str, run_ids: &[String], lease_secs: f64) -> DbResult<()> {
        let _ = (owner, run_ids, lease_secs);
        Ok(())
    }

    /// Give up `owner`'s lease on a run (it can be taken at once).
    async fn release_lease(&self, run_id: &str) -> DbResult<()> {
        let _ = run_id;
        Ok(())
    }

    /// Give up `owner`'s leases on its pending runs (they can be taken at once).
    async fn release_pending(&self, owner: &str) -> DbResult<()> {
        let _ = owner;
        Ok(())
    }

    /// Pending or running runs whose owner's lease ran out (or that have no owner).
    async fn expired_runs(&self) -> DbResult<Vec<Run>> {
        Ok(Vec::new())
    }

    /// Take over an expired run: owned by `owner` if it still was expired.
    async fn run_take(&self, run_id: &str, owner: &str, lease_secs: f64) -> DbResult<Option<Run>> {
        let _ = (run_id, owner, lease_secs);
        Ok(None)
    }

    /// Take over every expired run ([`Self::expired_runs`]) but those in `skip`, in queue order
    /// (oldest first): each owned by `owner` if it still was expired. Backends that can take them
    /// all at once override this (Postgres: one statement, one commit — taken one by one, a pass
    /// cost a commit per run and capped how fast a worker picks runs up).
    async fn take_expired(
        &self,
        owner: &str,
        lease_secs: f64,
        skip: &[String],
    ) -> DbResult<Vec<Run>> {
        let mut out = Vec::new();
        for run in self.expired_runs().await? {
            if skip.contains(&run.run_id) {
                continue;
            }
            if let Some(r) = self.run_take(&run.run_id, owner, lease_secs).await? {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Move a due cron's `next_run_date` from `due` to `next` if no one else did (several
    /// server instances share the crons: only the claimer fires it).
    async fn cron_claim(&self, id: &str, due: &str, next: &str) -> DbResult<bool> {
        let mut claimed = false;
        self.cron_modify(id, &mut |c: &mut Cron| {
            if c.next_run_date == due {
                c.next_run_date = next.to_string();
                claimed = true;
            }
        })
        .await?;
        Ok(claimed)
    }
}

/// In-process [`MetaStore`].
#[derive(Default)]
pub struct InMemoryMeta {
    assistants: Mutex<IndexMap<String, StoredAssistant>>,
    threads: Mutex<IndexMap<String, StoredThread>>,
    runs: Mutex<Runs>,
    crons: Mutex<IndexMap<String, Cron>>,
}

struct StoredAssistant {
    a: Assistant,
    versions: Vec<AssistantVersion>,
}

/// A thread as kept in memory: unless a run is on it, its state values are kept as JSON text and
/// parsed when the thread is read. Every thread keeps the last state of its last run; parsed it
/// took ~9x the text (a W1 thread 26 KB for 3 KB of JSON), the largest part of rs-dev's memory per
/// run.
/// The text round-trips exactly (`float_roundtrip`, `preserve_order`).
struct StoredThread {
    t: Thread,
    values_text: Option<Box<str>>,
}

impl StoredThread {
    fn new(t: Thread) -> Self {
        let mut s = StoredThread {
            t,
            values_text: None,
        };
        s.pack();
        s
    }

    /// Values as text, unless a run is on the thread (it is read and written again soon).
    fn pack(&mut self) {
        if self.t.status != crate::model::ThreadStatus::Busy
            && let Some(v) = self.t.values.take()
        {
            self.values_text = Some(v.to_string().into_boxed_str());
        }
    }

    fn unpack(&mut self) {
        if let Some(text) = self.values_text.take() {
            self.t.values = serde_json::from_str::<Value>(&text).ok();
        }
    }

    fn get(&self) -> Thread {
        let mut t = self.t.clone();
        if let Some(text) = &self.values_text {
            t.values = serde_json::from_str::<Value>(text).ok();
        }
        t
    }
}

/// Runs by id, with the run ids of each thread in creation order (a thread's runs are listed on
/// every run creation; scanning all runs would grow with uptime).
#[derive(Default)]
struct Runs {
    all: IndexMap<String, Run>,
    by_thread: std::collections::HashMap<String, Vec<String>>,
}

impl Runs {
    fn insert(&mut self, r: Run) {
        let old_thread = self.all.get(&r.run_id).map(|o| o.thread_id.clone());
        if old_thread.as_deref() != Some(r.thread_id.as_str()) {
            if let Some(t) = old_thread
                && let Some(v) = self.by_thread.get_mut(&t)
            {
                v.retain(|x| *x != r.run_id);
            }
            self.by_thread
                .entry(r.thread_id.clone())
                .or_default()
                .push(r.run_id.clone());
        }
        self.all.insert(r.run_id.clone(), r);
    }

    fn remove(&mut self, run_id: &str) -> Option<Run> {
        let r = self.all.shift_remove(run_id)?;
        if let Some(v) = self.by_thread.get_mut(&r.thread_id) {
            v.retain(|x| x != run_id);
            if v.is_empty() {
                self.by_thread.remove(&r.thread_id);
            }
        }
        Some(r)
    }
}

fn modify<T: Clone>(m: &Mutex<IndexMap<String, T>>, id: &str, f: Modify<'_, T>) -> Option<T> {
    let mut g = m.lock().unwrap();
    let r = g.get_mut(id)?;
    f(r);
    Some(r.clone())
}

#[async_trait]
impl MetaStore for InMemoryMeta {
    async fn assistant_get(&self, id: &str) -> DbResult<Option<Assistant>> {
        Ok(self.assistants.lock().unwrap().get(id).map(|s| s.a.clone()))
    }

    async fn assistant_create(
        &self,
        a: Assistant,
        versions: Vec<AssistantVersion>,
    ) -> DbResult<()> {
        self.assistants
            .lock()
            .unwrap()
            .insert(a.assistant_id.clone(), StoredAssistant { a, versions });
        Ok(())
    }

    async fn assistant_update(
        &self,
        id: &str,
        f: ModifyIf<'_, Assistant>,
    ) -> DbResult<Option<Assistant>> {
        let mut g = self.assistants.lock().unwrap();
        let Some(s) = g.get_mut(id) else {
            return Ok(None);
        };
        let mut a = s.a.clone();
        if !f(&mut a) {
            return Ok(None);
        }
        a.version = s.versions.iter().map(|v| v.version).max().unwrap_or(0) + 1;
        a.updated_at = crate::model::now();
        s.versions.push(a.current_version());
        s.a = a.clone();
        Ok(Some(a))
    }

    async fn assistant_versions(
        &self,
        id: &str,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<Option<Vec<AssistantVersion>>> {
        Ok(self
            .assistants
            .lock()
            .unwrap()
            .get(id)
            .filter(|s| visible(&s.a))
            .map(|s| s.versions.iter().rev().cloned().collect()))
    }

    async fn assistant_set_latest(
        &self,
        id: &str,
        version: i64,
        visible: Visible<'_, Assistant>,
    ) -> DbResult<SetLatest> {
        let mut g = self.assistants.lock().unwrap();
        let Some(s) = g.get_mut(id).filter(|s| visible(&s.a)) else {
            return Ok(SetLatest::NoAssistant);
        };
        let Some(v) = s.versions.iter().find(|v| v.version == version).cloned() else {
            return Ok(SetLatest::NoVersion);
        };
        s.a.set_latest(v);
        Ok(SetLatest::Set(Box::new(s.a.clone())))
    }

    async fn assistant_delete(&self, id: &str) -> DbResult<bool> {
        Ok(self.assistants.lock().unwrap().shift_remove(id).is_some())
    }

    async fn assistant_list(&self) -> DbResult<Vec<Assistant>> {
        Ok(self
            .assistants
            .lock()
            .unwrap()
            .values()
            .map(|s| s.a.clone())
            .collect())
    }

    async fn thread_get(&self, id: &str) -> DbResult<Option<Thread>> {
        Ok(self.threads.lock().unwrap().get(id).map(StoredThread::get))
    }

    async fn thread_metadata(&self, id: &str) -> DbResult<Option<Map<String, Value>>> {
        Ok(self
            .threads
            .lock()
            .unwrap()
            .get(id)
            .map(|stored| stored.t.metadata.clone()))
    }

    async fn thread_put(&self, t: Thread) -> DbResult<()> {
        self.threads
            .lock()
            .unwrap()
            .insert(t.thread_id.clone(), StoredThread::new(t));
        Ok(())
    }

    async fn thread_insert_new(&self, t: Thread) -> DbResult<bool> {
        let mut g = self.threads.lock().unwrap();
        if g.contains_key(&t.thread_id) {
            return Ok(false);
        }
        g.insert(t.thread_id.clone(), StoredThread::new(t));
        Ok(true)
    }

    async fn thread_modify(&self, id: &str, f: Modify<'_, Thread>) -> DbResult<Option<Thread>> {
        let mut g = self.threads.lock().unwrap();
        let Some(s) = g.get_mut(id) else {
            return Ok(None);
        };
        s.unpack();
        f(&mut s.t);
        let out = s.t.clone();
        s.pack();
        Ok(Some(out))
    }

    async fn thread_delete(&self, id: &str) -> DbResult<bool> {
        Ok(self.threads.lock().unwrap().shift_remove(id).is_some())
    }

    async fn thread_list(&self) -> DbResult<Vec<Thread>> {
        Ok(self
            .threads
            .lock()
            .unwrap()
            .values()
            .map(StoredThread::get)
            .collect())
    }

    async fn thread_ids(&self) -> DbResult<Vec<String>> {
        Ok(self.threads.lock().unwrap().keys().cloned().collect())
    }

    async fn run_get(&self, run_id: &str) -> DbResult<Option<Run>> {
        Ok(self.runs.lock().unwrap().all.get(run_id).cloned())
    }

    async fn run_put(&self, r: Run) -> DbResult<()> {
        self.runs.lock().unwrap().insert(r);
        Ok(())
    }

    async fn run_insert_new(&self, r: Run, _owner: Option<(&str, f64)>) -> DbResult<bool> {
        // the existence check and the insert under one lock
        let mut g = self.runs.lock().unwrap();
        if g.all.contains_key(&r.run_id) {
            return Ok(false);
        }
        g.insert(r);
        Ok(true)
    }

    async fn run_modify(&self, run_id: &str, f: Modify<'_, Run>) -> DbResult<Option<Run>> {
        let mut g = self.runs.lock().unwrap();
        Ok(g.all.get_mut(run_id).map(|r| {
            f(r);
            r.clone()
        }))
    }

    async fn run_delete(&self, run_id: &str) -> DbResult<bool> {
        Ok(self.runs.lock().unwrap().remove(run_id).is_some())
    }

    async fn run_list(&self, thread_id: &str) -> DbResult<Vec<Run>> {
        let g = self.runs.lock().unwrap();
        Ok(g.by_thread
            .get(thread_id)
            .map(|ids| ids.iter().filter_map(|id| g.all.get(id).cloned()).collect())
            .unwrap_or_default())
    }

    async fn run_list_active(&self) -> DbResult<Vec<Run>> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .all
            .values()
            .filter(|r| r.status.is_active())
            .cloned()
            .collect())
    }

    async fn cron_get(&self, id: &str) -> DbResult<Option<Cron>> {
        Ok(self.crons.lock().unwrap().get(id).cloned())
    }

    async fn cron_put(&self, c: Cron) -> DbResult<()> {
        self.crons.lock().unwrap().insert(c.cron_id.clone(), c);
        Ok(())
    }

    async fn cron_modify(&self, id: &str, f: Modify<'_, Cron>) -> DbResult<Option<Cron>> {
        Ok(modify(&self.crons, id, f))
    }

    async fn cron_delete(&self, id: &str) -> DbResult<bool> {
        Ok(self.crons.lock().unwrap().shift_remove(id).is_some())
    }

    async fn cron_list(&self) -> DbResult<Vec<Cron>> {
        Ok(self.crons.lock().unwrap().values().cloned().collect())
    }
}

#[cfg(test)]
mod stored_thread_tests {
    use super::*;
    use crate::model::ThreadStatus;
    use serde_json::json;

    /// Idle threads keep their values as text, read back exactly (key order, floats, `null`);
    /// a busy thread keeps them parsed.
    #[tokio::test]
    async fn thread_values_kept_as_text_round_trip() {
        let m = InMemoryMeta::default();
        let values = json!({"z": 1, "a": [0.1, 1e-7, 123456789.125, -0.0], "m": {"y": null, "b": "é\u{1F600}"}, "big": 18446744073709551615u64});
        let mut t = Thread::new("t1".into(), Map::new());
        t.values = Some(values.clone());
        m.thread_put(t).await.unwrap();
        assert!(
            m.threads.lock().unwrap()["t1"].t.values.is_none(),
            "idle values not packed"
        );
        let got = m.thread_get("t1").await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_string(&got.values).unwrap(),
            serde_json::to_string(&Some(values.clone())).unwrap()
        );
        // a run starts: kept parsed while busy, the returned record has the values
        let busy = m
            .thread_modify("t1", &mut |t: &mut Thread| t.status = ThreadStatus::Busy)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(busy.values, Some(values.clone()));
        assert!(m.threads.lock().unwrap()["t1"].values_text.is_none());
        // the run ends with new values: packed again
        let done = m
            .thread_modify("t1", &mut |t: &mut Thread| {
                t.status = ThreadStatus::Idle;
                t.values = Some(Value::Null);
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.values, Some(Value::Null));
        assert_eq!(
            m.thread_get("t1").await.unwrap().unwrap().values,
            Some(Value::Null)
        );
        assert_eq!(m.thread_list().await.unwrap()[0].values, Some(Value::Null));
        assert_eq!(m.thread_ids().await.unwrap(), vec!["t1".to_string()]);
    }
}
