//! Shared server state, its configuration, and the operations several routes use.

use std::sync::Arc;
use std::time::Duration;

use quantum_agent::checkpoint::base::Saver;
use quantum_agent::checkpoint::memory::MemorySaver;
use quantum_agent::checkpoint::serde::encrypted::{Cipher, MetaCodec};
use quantum_agent::graph::Graph;
use quantum_agent::store::base::Store;
use quantum_agent::store::memory::InMemoryStore;
use serde_json::{Map, Value, json};

use crate::error::{ApiError, ApiResult};
use crate::meta::{InMemoryMeta, MetaStore};
use crate::model::{Assistant, now};
use crate::registry::GraphRegistry;
use crate::runs::RunManager;
use crate::webhook::WebhookPolicy;
pub use crate::auth::{Auth, ReqAuth};
pub use crate::encryption::Encryption;
pub use crate::http::{HttpConfig, HttpOptions};

/// `uuid5` namespace of the default assistants' ids (the reference's `NAMESPACE_GRAPH`), so a
/// graph's default assistant has the same id on every server.
pub const NAMESPACE_GRAPH: uuid::Uuid = uuid::Uuid::from_u128(0x6ba7b821_9dad_11d1_80b4_00c04fd430c8);

/// The default assistant id of a graph.
pub fn default_assistant_id(graph_id: &str) -> String {
    uuid::Uuid::new_v5(&NAMESPACE_GRAPH, graph_id.as_bytes()).to_string()
}

/// `N_JOBS_PER_WORKER` (upstream, default 10): concurrent runs one instance executes; `0` is
/// the API-only mode (`queue.enabled` splits API and workers upstream).
pub fn worker_jobs() -> usize {
    std::env::var("N_JOBS_PER_WORKER").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(10)
}

/// `QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES` (upstream `langgraph-api>=0.17.0`, default 0 =
/// no limit): the byte limit of one thread-history response. A negative value prevents the
/// server from starting, so `None` here — the startup rejects it.
pub fn thread_history_max_state_bytes() -> Result<usize, String> {
    match std::env::var("QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES") {
        Err(_) => Ok(0),
        Ok(v) => {
            let t = v.trim();
            let parsed = t.parse::<i64>().map_err(|e| format!("invalid QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES {v:?}: {e}"))?;
            if parsed < 0 {
                return Err(format!("QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES must be non-negative, got {parsed}"));
            }
            Ok(parsed as usize)
        }
    }
}

/// Operational settings (flags / environment, see `main.rs`).
#[derive(Clone, Debug)]
pub struct Settings {
    /// How often the cron scheduler looks for due crons (`CRON_SCHEDULER_SLEEP_TIME`).
    pub cron_interval: Duration,
    /// How often expired threads are swept (thread TTL).
    pub ttl_sweep_interval: Duration,
    pub webhooks: WebhookPolicy,
    /// How long a finished run's event log stays joinable.
    pub stream_retention: Duration,
    /// Same for `stream_resumable` runs (replayable with `Last-Event-ID`):
    /// `RESUMABLE_STREAM_TTL_SECONDS`.
    pub resumable_retention: Duration,
    /// Largest accepted request body.
    pub max_body_bytes: usize,
    /// At shutdown: how long running runs get to reach a step boundary.
    pub shutdown_grace: Duration,
    /// TTL given to threads created without one (`checkpointer.ttl.default_ttl`).
    pub default_thread_ttl: Option<crate::model::ThreadTtl>,
    /// Retries of a run whose execution failed by losing its server (`BG_JOB_MAX_RETRIES`).
    pub max_retries: u32,
    /// `BG_JOB_MAX_DRAINS` (upstream default 50): a run drained more often than this fails at
    /// claim — drains are handoffs, not failures, so they don't count against the retry limit.
    pub max_drains: u32,
    /// `QUANTUM_AGENT_THREAD_HISTORY_MAX_STATE_BYTES` (default 0 = unlimited): the largest
    /// JSON-encoded size of a thread-history response; the next state past it ends the list
    /// (the most recent state is always included).
    pub thread_history_max_state_bytes: usize,
}

/// `BG_JOB_MAX_DRAINS` (upstream `langgraph_api.config`, default 50): a run drained more often
/// than this fails at claim. A negative value fails the startup (upstream's `env(cast=int)`
/// would raise there too).
pub fn max_drains() -> Result<u32, String> {
    match std::env::var("BG_JOB_MAX_DRAINS") {
        Err(_) => Ok(50),
        Ok(v) => {
            let n = v.trim().parse::<i64>().map_err(|e| format!("invalid BG_JOB_MAX_DRAINS {v:?}: {e}"))?;
            u32::try_from(n).map_err(|_| format!("BG_JOB_MAX_DRAINS must be non-negative, got {n}"))
        }
    }
}

/// `RESUMABLE_STREAM_TTL_SECONDS` (upstream `langgraph_api.config`, default 120 s): how long a
/// finished resumable run's events stay replayable.
pub fn resumable_stream_ttl() -> Duration {
    let secs = std::env::var("RESUMABLE_STREAM_TTL_SECONDS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(120);
    Duration::from_secs(secs)
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            cron_interval: Duration::from_secs(5),
            ttl_sweep_interval: Duration::from_secs(300),
            webhooks: WebhookPolicy::default(),
            stream_retention: Duration::from_secs(600),
            resumable_retention: resumable_stream_ttl(),
            max_body_bytes: 32 * 1024 * 1024,
            shutdown_grace: Duration::from_secs(30),
            default_thread_ttl: None,
            max_retries: 3,
            max_drains: 50,
            thread_history_max_state_bytes: thread_history_max_state_bytes().unwrap_or(0),
        }
    }
}

/// Server configuration: graphs, the checkpointer, the long-term store, record storage and
/// settings.
pub struct ServerConfig {
    pub graphs: GraphRegistry,
    pub(crate) backends: Backends,
    pub meta: Arc<dyn MetaStore>,
    pub settings: Settings,
    /// Custom authentication / authorization (`quantum-agent.json` `auth`).
    pub auth: Option<Auth>,
    /// Custom at-rest encryption of records, store values and checkpoints (`encryption`).
    pub encryption: Option<Arc<Encryption>>,
    /// `http` options and custom routes (`http.app`).
    pub http: HttpConfig,
    /// UI component bundles (`ui`).
    pub ui: crate::ui::UiConfig,
    /// Shared run event log and run claims across server instances (Postgres).
    pub cluster: Option<Arc<dyn crate::cluster::Cluster>>,
}

pub(crate) enum SaverSource {
    Memory(MemorySaver),
    #[cfg(feature = "postgres")]
    Postgres(quantum_agent_checkpoint_postgres::PgSaver),
    Custom(Saver),
}

impl SaverSource {
    pub(crate) fn with_cipher_if_builtin(self, cipher: Arc<dyn Cipher>) -> Self {
        match self {
            SaverSource::Memory(m) => SaverSource::Memory(m.with_cipher(cipher)),
            #[cfg(feature = "postgres")]
            SaverSource::Postgres(p) => SaverSource::Postgres(p.with_cipher(cipher)),
            SaverSource::Custom(s) => SaverSource::Custom(s),
        }
    }
}

pub(crate) enum StoreSource {
    Memory(InMemoryStore),
    #[cfg(feature = "postgres")]
    Postgres(quantum_agent_checkpoint_postgres::PostgresStore),
    Custom(Store),
}

#[derive(Clone)]
pub(crate) struct Persistence {
    pub(crate) saver: Saver,
    pub(crate) store: Store,
    owned_saver: bool,
    owned_store: bool,
    /// The store encrypts its values itself (Postgres with `encryption`): the API passes plaintext.
    pub(crate) store_codec: bool,
}

impl Persistence {
    fn finish(sources: Sources, store_codec: bool, meta_codec: Option<Arc<dyn MetaCodec>>) -> Self {
        let Sources { saver, store } = sources;
        let (saver, owned_saver) = match saver {
            SaverSource::Memory(m) => (Saver::new(m), true),
            #[cfg(feature = "postgres")]
            SaverSource::Postgres(p) => (Saver::new(p), true),
            SaverSource::Custom(s) => (s, false),
        };
        let saver = match meta_codec {
            Some(c) => Saver::encrypted(saver, c),
            None => saver,
        };
        let (store, owned_store) = match store {
            StoreSource::Memory(m) => (Store::new(m), true),
            #[cfg(feature = "postgres")]
            StoreSource::Postgres(p) => (Store::new(p), true),
            StoreSource::Custom(s) => (s, false),
        };
        Persistence {
            saver,
            store,
            owned_saver,
            owned_store,
            store_codec,
        }
    }

    pub(crate) fn owned_saver(&self) -> Option<&Saver> {
        self.owned_saver.then_some(&self.saver)
    }

    pub(crate) fn owned_store(&self) -> Option<&Store> {
        self.owned_store.then_some(&self.store)
    }
}

pub(crate) enum Backends {
    Configured(Box<Sources>),
    Prepared(Persistence),
}

pub(crate) struct Sources {
    pub(crate) saver: SaverSource,
    pub(crate) store: StoreSource,
}

impl ServerConfig {
    /// In-memory checkpointer, store and records.
    pub fn in_memory(graphs: GraphRegistry) -> Self {
        Self::in_memory_with_store(graphs, Default::default())
    }

    /// In memory, with a store index (`store.index`; item TTL is not swept in memory, as in the
    /// reference's in-memory runtime).
    pub fn in_memory_with_store(graphs: GraphRegistry, store: crate::embeddings::StoreOptions) -> Self {
        ServerConfig {
            graphs,
            backends: Backends::Configured(Box::new(Sources {
                saver: SaverSource::Memory(MemorySaver::default()),
                store: StoreSource::Memory(InMemoryStore::new(store.index)),
            })),
            meta: Arc::new(InMemoryMeta::default()),
            settings: Settings::default(),
            auth: None,
            encryption: None,
            http: HttpConfig::default(),
            ui: Default::default(),
            cluster: None,
        }
    }

    /// Wrap the record store and checkpointer for `encryption` now (otherwise done when the
    /// server starts), so the wrapped ones can be shared before. Without custom encryption,
    /// `QUANTUM_AGENT_AES_KEY` (upstream `EncryptedSerializer.from_pycryptodome_aes`) encrypts the
    /// checkpointer's blobs at rest with AES-EAX.
    pub fn prepare(mut self) -> Self {
        let Backends::Configured(sources) = self.backends else {
            return self;
        };
        let mut sources = *sources;
        let (mut store_codec, mut meta_codec) = (false, None);
        if let Some(enc) = &self.encryption {
            let wrapped = crate::encryption::wrap(enc.clone(), self.meta, sources);
            (self.meta, sources, store_codec, meta_codec) = (
                wrapped.meta,
                wrapped.sources,
                wrapped.store_codec,
                wrapped.meta_codec,
            );
        } else if let Ok(key) = std::env::var("QUANTUM_AGENT_AES_KEY")
            && !key.is_empty()
        {
            let made: Result<Arc<dyn Cipher>, String> =
                if std::env::var("QUANTUM_AGENT_AES_FALLBACK_KEYS").is_ok_and(|v| !v.trim().is_empty())
                    || std::env::var("QUANTUM_AGENT_AES_LEGACY_KEY").is_ok_and(|v| !v.trim().is_empty())
                {
                    quantum_agent::checkpoint::serde::encrypted::RotatingCipher::from_env()
                        .map(|c| Arc::new(c) as Arc<dyn Cipher>)
                } else {
                    quantum_agent::checkpoint::serde::encrypted::AesEax::new(key.as_bytes())
                        .map(|c| Arc::new(c) as Arc<dyn Cipher>)
                };
            match made {
                Ok(cipher) => sources.saver = sources.saver.with_cipher_if_builtin(cipher),
                Err(e) => tracing::error!("QUANTUM_AGENT_AES_KEY rejected: {e}"),
            }
        }
        self.backends = Backends::Prepared(Persistence::finish(sources, store_codec, meta_codec));
        self
    }

    pub(crate) fn persistence(&self) -> &Persistence {
        match &self.backends {
            Backends::Prepared(p) => p,
            Backends::Configured(..) => panic!("ServerConfig::prepare before persistence"),
        }
    }

    pub(crate) fn set_checkpointer(&mut self, s: Saver) {
        match &mut self.backends {
            Backends::Configured(sources) => sources.saver = SaverSource::Custom(s),
            Backends::Prepared(_) => panic!("the checkpointer is set before ServerConfig::prepare"),
        }
    }

    pub(crate) fn set_store(&mut self, s: Store) {
        match &mut self.backends {
            Backends::Configured(sources) => sources.store = StoreSource::Custom(s),
            Backends::Prepared(_) => panic!("the store is set before ServerConfig::prepare"),
        }
    }

    /// Serve with custom auth.
    pub fn with_auth(mut self, auth: Auth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Encrypt records, store values and checkpoints at rest.
    pub fn with_encryption(mut self, enc: Encryption) -> Self {
        let enc = Arc::new(enc);
        self.encryption = Some(enc);
        self
    }

    /// Merge custom routes (`http.app`).
    pub fn with_routes(mut self, routes: axum::Router) -> Self {
        self.http.app = Some(routes);
        self
    }

    /// Everything in Postgres at `uri`: the server's records, the checkpointer and the store, with
    /// their migrations applied. The checkpointer takes its connections from the records pool, and
    /// that pool's and the store's count in one budget of `pool` ([`crate::pg::connection_budget`];
    /// upstream's one pool of `LANGGRAPH_POSTGRES_POOL_MAX_SIZE`): the process never has more open.
    #[cfg(feature = "postgres")]
    pub async fn postgres(graphs: GraphRegistry, uri: &str, pool: usize) -> Result<Self, String> {
        Self::postgres_with_store(graphs, uri, pool, Default::default()).await
    }

    /// Postgres, with a store index (pgvector) and item TTL (swept in the background).
    #[cfg(feature = "postgres")]
    pub async fn postgres_with_store(graphs: GraphRegistry, uri: &str, pool: usize, so: crate::embeddings::StoreOptions) -> Result<Self, String> {
        let budget = crate::pg::connection_budget(pool);
        let wait = crate::pg::pool_timeout();
        let no_permit = || format!("postgres: no connection free in the pool of {} after {:?}", budget.max(), wait);
        let meta = crate::pg::PgMeta::connect_budgeted(uri, budget.clone(), wait).await?;
        crate::pg::migrate_checkpointer(uri, Some(budget.take(budget.id(), wait).await.ok_or_else(no_permit)?)).await?;
        let saver = quantum_agent_checkpoint_postgres::PgSaver::on_pool(meta.saver_pool()).with_window(quantum_agent_checkpoint_postgres::Window::Always).with_server_json();
        let has_ttl = so.ttl.is_some();
        let store_conns = crate::pg::pipelined_connections(pool);
        let store = quantum_agent_checkpoint_postgres::PostgresStore::connect_budgeted(uri, store_conns, budget.clone(), wait, so.index, Default::default(), so.ttl)
            .await
            .map_err(|e| format!("store: {}", e.repr()))?;
        // serialized with the other instances' setup (the store's own migrations take no lock)
        let lock_permit = budget.take(budget.id(), wait).await.ok_or_else(no_permit)?;
        crate::pg::migration_locked(uri, Some(lock_permit), async { store.setup(None).await.map_err(|e| format!("store migrations: {}", e.repr())) }).await?;
        if has_ttl {
            store.start_ttl_sweeper(None);
        }
        // the cross-instance channel: Redis (`REDIS_URI`, required as in upstream's production
        // stack); for development and tests, `QUANTUM_AGENT_ALLOW_PG_CHANNEL=true` puts it on
        // Postgres (`LISTEN`/`NOTIFY`) and `QUANTUM_AGENT_CLUSTER=false` drops it (one instance
        // owns the database)
        let cluster: Option<Arc<dyn crate::cluster::Cluster>> = if std::env::var("QUANTUM_AGENT_CLUSTER").is_ok_and(|v| matches!(v.as_str(), "false" | "0" | "no")) {
            None
        } else if let Some(r) = crate::cluster::redis_uri() {
            tracing::info!("cross-instance channel: redis");
            Some(Arc::new(crate::cluster::RedisCluster::connect(&r, uri).await?))
        } else if std::env::var("QUANTUM_AGENT_ALLOW_PG_CHANNEL").is_ok_and(|v| matches!(v.as_str(), "true" | "1" | "yes")) {
            // dev/test only: Postgres carries the cross-instance channel too
            tracing::warn!("REDIS_URI is not set: the cross-instance channel runs on Postgres (QUANTUM_AGENT_ALLOW_PG_CHANNEL; not the production stack)");
            Some(Arc::new(crate::cluster::PgCluster::connect(uri).await?))
        } else {
            // the production stack needs Redis as upstream's does (`langgraph_api.config` reads
            // `REDIS_URI` without a default: starlette's missing-config error)
            return Err("Config 'REDIS_URI' is missing, and has no default.".into());
        };
        Ok(ServerConfig {
            graphs,
            backends: Backends::Configured(Box::new(Sources { saver: SaverSource::Postgres(saver), store: StoreSource::Postgres(store) })),
            meta: Arc::new(meta),
            settings: Settings::default(),
            auth: None,
            encryption: None,
            http: HttpConfig::default(),
            ui: Default::default(),
            cluster,
        })
    }
}

/// Everything a request handler can reach.
pub struct AppState {
    pub graphs: GraphRegistry,
    pub saver: Saver,
    pub store: Store,
    pub meta: Arc<dyn MetaStore>,
    pub auth: Option<Arc<Auth>>,
    pub encryption: Option<Arc<Encryption>>,
    /// Store values are encrypted by the store (Postgres with `encryption`): the API passes
    /// plaintext.
    pub store_codec: bool,
    pub http_cfg: HttpOptions,
    pub ui: crate::ui::UiConfig,
    pub cluster: Option<Arc<dyn crate::cluster::Cluster>>,
    /// Graph descriptions (`quantum-agent.json` graph `description`), set on default assistants.
    pub graph_descriptions: std::collections::HashMap<String, String>,
    pub runs: RunManager,
    pub settings: Settings,
    /// Webhook client.
    pub http: reqwest::Client,
    /// Turns true at shutdown (background loops stop, running graphs drain).
    pub stop: tokio::sync::watch::Sender<bool>,
    /// Heartbeats of the supervised background loops (`/ok?check_db=1`).
    pub loops: Arc<crate::supervise::Loops>,
    /// `N_JOBS_PER_WORKER` (upstream, default 10): concurrent runs this instance executes; a
    /// run past the cap stays pending until a slot frees. `0`: this instance executes nothing
    /// (the reference's API-only mode, `queue.enabled` with workers elsewhere).
    pub worker_slots: Arc<tokio::sync::Semaphore>,
    /// The slots' capacity (`N_JOBS_PER_WORKER`), kept for `/metrics` (`lg_api_workers_max`).
    pub workers_max: usize,
    /// Runs currently executing here (`lg_api_workers_active`).
    pub workers_active: Arc<std::sync::atomic::AtomicUsize>,
    /// This server's own router in process (relative webhooks), set when it serves.
    pub self_call: std::sync::OnceLock<quantum_agent_sdk::LoopbackService>,
}

/// The state handlers share.
pub type App = Arc<AppState>;

impl AppState {
    /// Build the state and create one default assistant per graph (`created_by: system`).
    pub async fn new(cfg: ServerConfig) -> App {
        Self::build(cfg).await.0
    }

    /// The state and the custom routes (`http.app`) to mount.
    pub async fn build(cfg: ServerConfig) -> (App, Option<axum::Router>) {
        let cfg = cfg.prepare();
        let Backends::Prepared(Persistence { saver, store, store_codec, .. }) = cfg.backends else { unreachable!("prepared above") };
        let meta = cfg.meta;
        let graph_descriptions = cfg.graphs.descriptions();
        let HttpConfig { app: routes, options: http_cfg } = cfg.http;
        let app = Arc::new(AppState {
            graphs: cfg.graphs,
            saver,
            store,
            meta,
            auth: cfg.auth.map(Arc::new),
            encryption: cfg.encryption,
            store_codec,
            http_cfg,
            ui: cfg.ui,
            runs: RunManager::new(cfg.cluster.clone(), cfg.settings.resumable_retention),
            cluster: cfg.cluster,
            graph_descriptions,
            settings: cfg.settings,
            http: crate::webhook::client(),
            stop: tokio::sync::watch::channel(false).0,
            loops: Default::default(),
            worker_slots: Arc::new(tokio::sync::Semaphore::new(worker_jobs())),
            workers_max: worker_jobs(),
            workers_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            self_call: Default::default(),
        });
        // the database may still be starting: keep trying (the server does not listen before)
        let mut delay = Duration::from_millis(200);
        while let Err(e) = app.register_graphs().await {
            tracing::warn!(error = %e, "registering the graphs' default assistants failed; retrying");
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
        (app, routes)
    }

    /// Create one default assistant per graph (`created_by: system`), or patch a changed
    /// description onto it, a new version (`register_graph`).
    async fn register_graphs(&self) -> crate::meta::DbResult<()> {
        for gid in self.graphs.ids() {
            let id = default_assistant_id(&gid);
            let description = self.graph_descriptions.get(&gid).cloned();
            if let Some(a) = self.meta.assistant_get(&id).await? {
                if a.description != description {
                    self.meta
                        .assistant_update(&id, &mut |a: &mut Assistant| {
                            a.description = description.clone();
                            true
                        })
                        .await?;
                }
                continue;
            }
            let mut md = Map::new();
            md.insert("created_by".into(), json!("system"));
            let a = new_assistant(id, gid.clone(), json!({}), json!({}), md, gid, description);
            let v = a.current_version();
            self.meta.assistant_create(a, vec![v]).await?;
        }
        Ok(())
    }

    /// Run the resource handler of `(resource, action)` (custom auth): the filter records must
    /// match and the value as the handler left it.
    pub async fn authorize(&self, who: &ReqAuth, resource: &str, action: &str, value: Value) -> ApiResult<(Option<Map<String, Value>>, Value)> {
        crate::auth::handle_event(self.auth.as_deref(), who, resource, action, value).await
    }

    /// The assistant id a request names (upstream's `get_assistant_id`): a registered graph id
    /// means its default assistant, anything else is the id as given.
    pub fn assistant_id(&self, id_or_graph: &str) -> String {
        if self.graphs.get(id_or_graph).is_some() { default_assistant_id(id_or_graph) } else { id_or_graph.to_string() }
    }

    /// An assistant by id, or a graph id meaning its default assistant ([`assistant_id`](Self::assistant_id)):
    /// one lookup, as upstream (assistant ids are UUIDs, so no assistant has a graph's name).
    pub async fn assistant(&self, id_or_graph: &str) -> ApiResult<Option<Assistant>> {
        let id = self.assistant_id(id_or_graph);
        if uuid::Uuid::parse_str(&id).is_err() {
            return Ok(None);
        }
        Ok(self.meta.assistant_get(&id).await?)
    }

    /// The compiled graph of an assistant.
    pub fn graph(&self, graph_id: &str) -> ApiResult<Arc<Graph>> {
        self.graphs.get(graph_id).map(|g| g.graph.clone()).ok_or_else(|| ApiError::not_found(format!("Graph '{graph_id}' not found")))
    }

    /// `dev_error` on every runtime but upstream's Postgres one, where its detail becomes `on_postgres()`.
    pub fn worded(&self, dev_error: ApiError, on_postgres: impl FnOnce() -> String) -> ApiError {
        if self.meta.is_postgres_runtime() { ApiError { detail: on_postgres(), ..dev_error } } else { dev_error }
    }

    /// 404 for a thread that is missing (or that the request's auth filter hides).
    pub fn thread_missing(&self, id: &str) -> ApiError {
        self.worded(ApiError::not_found(format!("Thread with ID {id} not found")), || format!("thread {id} not found"))
    }

    /// `Graph 'x' not found. Expected one of: [...]`.
    pub fn graph_not_found(&self, graph_id: &str) -> ApiError {
        let mut ids = self.graphs.ids();
        ids.sort();
        let list = ids.iter().map(|i| format!("'{i}'")).collect::<Vec<_>>().join(", ");
        ApiError::not_found(format!("Graph '{graph_id}' not found. Expected one of: [{list}]"))
    }

    pub fn shutting_down(&self) -> bool {
        *self.stop.borrow()
    }
}

/// A new assistant at version 1.
pub fn new_assistant(
    assistant_id: String,
    graph_id: String,
    config: Value,
    context: Value,
    metadata: Map<String, Value>,
    name: String,
    description: Option<String>,
) -> Assistant {
    let t = now();
    Assistant {
        assistant_id,
        graph_id,
        config,
        context,
        metadata,
        name,
        description,
        created_at: t.clone(),
        updated_at: t,
        version: 1,
    }
}

/// Resolves once the shutdown flag turns true.
pub async fn stopped(rx: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = rx.wait_for(|s| *s).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Identity;
    impl MetaCodec for Identity {
        fn encrypt_meta(&self, _: &mut Value) {}
        fn decrypt_meta(&self, _: &mut Value) {}
    }

    /// A user checkpointer keeps its own data (`quantum-agent dev` saves only the server's), also
    /// when checkpoint metadata encryption wraps it; the wrapper once made it look built-in.
    #[test]
    fn a_user_checkpointer_stays_the_users_under_metadata_encryption() {
        let user = Saver::from_base(Arc::new(
            quantum_agent::checkpoint::base::ExampleSaver::default(),
        ));
        let sources = Sources {
            saver: SaverSource::Custom(user),
            store: StoreSource::Memory(InMemoryStore::new(None)),
        };
        let p = Persistence::finish(sources, false, Some(Arc::new(Identity)));
        assert!(p.owned_saver().is_none());
        assert!(p.owned_store().is_some());
    }
}
