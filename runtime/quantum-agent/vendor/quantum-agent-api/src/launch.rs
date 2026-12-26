//! Serving graphs registered in code: the entry point of the server binaries that the
//! `quantum-agent` CLI (`crates/quantum-agent-cli`) generates for a `quantum-agent.json`.
//!
//! A `quantum-agent.json` graph entry `"<crate dir>:<function>"` names a function of a user crate
//! that returns a graph (`Graph`, `Arc<Graph>`, a typed `Compiled<S>`, or a `Result` of one).
//! The generated `main` registers each function with [`register_graph`] and calls [`main`]:
//!
//! ```no_run
//! # fn build_graph() -> Result<quantum_agent::graph::Graph, quantum_agent::errors::Fail> { unimplemented!() }
//! fn main() {
//!     quantum_agent_api::launch::main(|graphs| {
//!         quantum_agent_api::launch::register_graph(graphs, "agent", build_graph)?;
//!         Ok(())
//!     })
//! }
//! ```
//!
//! [`main`] reads the server options (flags win over environment
//! variables; there is no `--specs`):
//!
//! | flag | env | default |
//! |---|---|---|
//! | `--host` | `QUANTUM_AGENT_SERVER_HOST` (upstream), else `QUANTUM_AGENT_HOST` | `127.0.0.1` |
//! | `--port` | `PORT` | `2024` |
//! | `--database-uri` | `DATABASE_URI`, else `POSTGRES_URI` | in-memory persistence |
//! | — | `REDIS_URI_CUSTOM` / `REDIS_URI`: **required with Postgres** (the production stack; `REDIS_KEY_PREFIX`, `REDIS_CONNECT_TIMEOUT`) | — (`QUANTUM_AGENT_ALLOW_PG_CHANNEL=true`, dev/test: Postgres `LISTEN`/`NOTIFY` instead) |
//! | `--pool-size` | `QUANTUM_AGENT_POSTGRES_POOL_MAX_SIZE` (upstream), else `QUANTUM_AGENT_POOL_SIZE` | `150` (upstream's; the process's one Postgres connection budget, at least 4: the records pool, which the checkpointer shares as upstream's checkpointer shares its one pool, and the store count in it — connections opened on demand, idle ones passed to the component that needs one; the store opens one at start and more on demand, as upstream's pool from `min_size` 1; the store keeps at most `min(pool, QUANTUM_AGENT_PG_PIPELINE_CONNECTIONS` (10)`)) |
//! | `--cron-interval` (s) | `CRON_SCHEDULER_SLEEP_TIME` | `5` |
//! | `--ttl-sweep-interval` (s) | `THREAD_TTL_SWEEP_INTERVAL` | `300` |
//! | `--max-body-bytes` | `HTTP_MAX_REQUEST_BODY_BYTES` (upstream), else `QUANTUM_AGENT_MAX_BODY_BYTES` | `33554432` |
//! | `--shutdown-grace` (s) | `BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS` (upstream, default 180, max 3600), else `QUANTUM_AGENT_SHUTDOWN_GRACE` | `30` |
//! | `--host` | `QUANTUM_AGENT_SERVER_HOST` (upstream), else `QUANTUM_AGENT_HOST` | `127.0.0.1` |
//! | `--webhook-allow-loopback` | `QUANTUM_AGENT_WEBHOOK_ALLOW_LOOPBACK=true`, or `QUANTUM_AGENT_WEBHOOKS` (`quantum-agent.json` `webhooks`) with `url.disable_loopback: false` | off |
//! | `--log-format text\|json` | `LOG_JSON=true` (upstream), else `LOG_FORMAT` | `text` |
//!
//! `quantum-agent.json` settings arrive as JSON in environment variables, as upstream passes them:
//! `QUANTUM_AGENT_WEBHOOKS` (`webhooks`), `QUANTUM_AGENT_HTTP` (`http`), `QUANTUM_AGENT_STORE` (`store`),
//! `QUANTUM_AGENT_CHECKPOINTER` (`checkpointer`), `QUANTUM_AGENT_AUTH` (`auth`: `disable_studio_auth`;
//! the handlers are code, see [`Setup::auth`]), `QUANTUM_AGENT_ENCRYPTION` (`encryption`, likewise),
//! `QUANTUM_AGENT_UI` / `QUANTUM_AGENT_UI_ROOT_DIR` (`ui` bundles). `BG_JOB_MAX_RETRIES` (3) bounds retries
//! of runs cut off by a lost server, `QUANTUM_AGENT_RUN_LEASE_SECS` (60) is the run lease of instances sharing a
//! database.
//!
//! `<binary> healthcheck` asks the server on `127.0.0.1:$PORT` for `/ok` and exits 0 when it
//! answers (used as the container health check: runtime images carry no curl).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use quantum_agent::errors::{Fail, fail};
use quantum_agent::graph::Graph;
use quantum_agent::typed::Compiled;

use crate::registry::{CompileOverrides, GraphFactory, GraphRegistry};
use crate::state::ServerConfig;

/// A graph as a user function returns it: owned (rebuildable per run with other interrupt
/// nodes) or shared (served as is).
pub enum ServedGraph {
    Owned(Box<Graph>),
    Shared(Arc<Graph>),
}

/// What a graph function may return.
pub trait IntoServedGraph {
    fn into_served_graph(self) -> Result<ServedGraph, Fail>;
}

impl IntoServedGraph for Graph {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        Ok(ServedGraph::Owned(Box::new(self)))
    }
}

impl IntoServedGraph for Arc<Graph> {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        Ok(match Arc::try_unwrap(self) {
            Ok(g) => ServedGraph::Owned(Box::new(g)),
            Err(g) => ServedGraph::Shared(g),
        })
    }
}

impl<S: quantum_agent::typed::State> IntoServedGraph for Compiled<S> {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        self.graph.into_served_graph()
    }
}

impl<T: IntoServedGraph> IntoServedGraph for Result<T, Fail> {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        self?.into_served_graph()
    }
}

impl<T: IntoServedGraph> IntoServedGraph for Result<T, String> {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        self.map_err(|e| fail("ValueError", e))?.into_served_graph()
    }
}

impl<T: IntoServedGraph> IntoServedGraph for Result<T, Box<dyn std::error::Error + Send + Sync>> {
    fn into_served_graph(self) -> Result<ServedGraph, Fail> {
        self.map_err(|e| fail("ValueError", e.to_string()))?.into_served_graph()
    }
}

/// Set a run's `interrupt_before`/`interrupt_after` on a freshly built graph (they replace the
/// compiled ones, as run-level interrupts do upstream).
fn apply_overrides(g: &mut Graph, ov: &CompileOverrides) -> Result<(), Fail> {
    for n in ov.interrupt_before.iter().chain(&ov.interrupt_after).flatten() {
        if !g.nodes.contains_key(n) || n.starts_with("__") {
            return Err(fail("ValueError", format!("Interrupt node `{n}` not found")));
        }
    }
    if let Some(v) = &ov.interrupt_before {
        g.interrupt_before = v.clone();
    }
    if let Some(v) = &ov.interrupt_after {
        g.interrupt_after = v.clone();
    }
    Ok(())
}

/// Serve the graph `build` returns under `graph_id`. An owned graph is rebuilt by calling
/// `build` again for runs that set `interrupt_before`/`interrupt_after`; a shared one
/// (`Arc<Graph>` held elsewhere too) is served as is and refuses such runs.
pub fn register_graph<F, T>(graphs: &mut GraphRegistry, graph_id: &str, build: F) -> Result<(), String>
where
    F: Fn() -> T + Send + Sync + 'static,
    T: IntoServedGraph,
{
    let err = |e: Fail| format!("graph {graph_id}: {}", e.repr());
    match build().into_served_graph().map_err(err)? {
        ServedGraph::Shared(g) => {
            graphs.register(graph_id, g);
        }
        ServedGraph::Owned(first) => {
            let first = Mutex::new(Some(*first));
            let factory: GraphFactory = Arc::new(move |ov: &CompileOverrides| {
                let cached = if ov.is_empty() { first.lock().unwrap_or_else(|p| p.into_inner()).take() } else { None };
                let mut g = match cached {
                    Some(g) => g,
                    None => match build().into_served_graph()? {
                        ServedGraph::Owned(g) => *g,
                        ServedGraph::Shared(_) => {
                            return Err(fail("ValueError", "the graph function returned a shared graph; run-level interrupts need a new graph per call"));
                        }
                    },
                };
                apply_overrides(&mut g, ov)?;
                Ok(g)
            });
            graphs.register_factory(graph_id, factory).map_err(err)?;
        }
    }
    Ok(())
}

/// Server options from flags and environment variables (see the module docs).
#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub host: String,
    pub port: String,
    pub database_uri: Option<String>,
    pub pool_size: usize,
    pub cron_interval: f64,
    pub ttl_sweep_interval: f64,
    pub max_body_bytes: usize,
    pub shutdown_grace: f64,
    pub webhook_allow_loopback: bool,
    pub log_format: String,
}

const USAGE: &str = "usage: <server> [worker] [--host H] [--port P] [--database-uri URI] [--pool-size N] [--cron-interval S]
       [--ttl-sweep-interval S] [--max-body-bytes N] [--shutdown-grace S] [--webhook-allow-loopback]
       [--log-format text|json]
       <server> healthcheck";

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
}

/// First variable set (in order) with a non-empty value; the Rust names come last so an
/// upstream variable (`BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS`, `HTTP_MAX_REQUEST_BODY_BYTES`, …)
/// wins when both are set — env files and Helm charts written for the reference image drop in.
/// Upstream's `LANGGRAPH_POSTGRES_POOL_MAX_SIZE` default (`langgraph_api.config`: 150): the most
/// connections one server process's Postgres pool opens. Upstream's pool (`psycopg_pool`,
/// `langgraph_runtime_postgres.database.create_pool`) opens them on demand from
/// `min_size` 1 and waits `QUANTUM_AGENT_CHECKPOINTER_POSTGRES_POOL_TIMEOUT_SECONDS` (15) for a free
/// one; the records pool, the checkpointer and the store here do the same (each opens one at
/// start, more on demand).
pub const POOL_MAX_SIZE_DEFAULT: usize = 150;

fn env_first(keys: &[&str], default: &str) -> String {
    keys.iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_else(|| default.to_string())
}

/// `LOG_JSON=true` (upstream) is the `text|json` `LOG_FORMAT` (Rust).
fn log_format() -> String {
    match std::env::var("LOG_JSON").as_deref() {
        Ok(v) if matches!(v.trim(), "1" | "true" | "yes") => "json".to_string(),
        _ => env_first(&["LOG_FORMAT"], "text"),
    }
}

fn num<T: std::str::FromStr>(name: &str, v: &str) -> Result<T, String> {
    v.parse().map_err(|_| format!("invalid {name}: {v:?}"))
}

/// `QUANTUM_AGENT_WEBHOOKS` (`quantum-agent.json` `webhooks`): loopback targets are allowed when
/// `url.disable_loopback` is `false`.
fn webhooks_allow_loopback(raw: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(raw).ok().and_then(|v| v.pointer("/url/disable_loopback").and_then(serde_json::Value::as_bool)) == Some(false)
}

impl LaunchOptions {
    /// Environment first, then `args` (without the program name).
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut o = LaunchOptions {
            host: env_first(&["QUANTUM_AGENT_SERVER_HOST", "QUANTUM_AGENT_HOST"], "127.0.0.1"),
            port: env_or("PORT", "2024"),
            // `DATABASE_URI`, else `POSTGRES_URI` (`langgraph_api.config`)
            database_uri: ["DATABASE_URI", "POSTGRES_URI"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())),
            pool_size: num("pool size", &env_first(&["QUANTUM_AGENT_POSTGRES_POOL_MAX_SIZE", "QUANTUM_AGENT_POOL_SIZE"], &POOL_MAX_SIZE_DEFAULT.to_string()))?,
            cron_interval: num("CRON_SCHEDULER_SLEEP_TIME", &env_or("CRON_SCHEDULER_SLEEP_TIME", "5"))?,
            ttl_sweep_interval: num("THREAD_TTL_SWEEP_INTERVAL", &env_or("THREAD_TTL_SWEEP_INTERVAL", "300"))?,
            max_body_bytes: num("max body bytes", &env_first(&["HTTP_MAX_REQUEST_BODY_BYTES", "QUANTUM_AGENT_MAX_BODY_BYTES"], "33554432"))?,
            shutdown_grace: {
                // `BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS` (upstream): default 180, capped at 3600
                let grace: f64 = if std::env::var("BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS").is_ok_and(|v| !v.is_empty()) {
                    num("BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS", &env_or("BG_JOB_SHUTDOWN_GRACE_PERIOD_SECS", "180"))?
                } else {
                    num("QUANTUM_AGENT_SHUTDOWN_GRACE", &env_or("QUANTUM_AGENT_SHUTDOWN_GRACE", "30"))?
                };
                grace.min(3600.0)
            },
            webhook_allow_loopback: matches!(env_or("QUANTUM_AGENT_WEBHOOK_ALLOW_LOOPBACK", "false").as_str(), "1" | "true" | "yes")
                || std::env::var("QUANTUM_AGENT_WEBHOOKS").is_ok_and(|w| webhooks_allow_loopback(&w)),
            log_format: log_format(),
        };
        let mut args = args.into_iter();
        while let Some(a) = args.next() {
            let mut val = || args.next().ok_or_else(|| format!("{a} needs a value"));
            match a.as_str() {
                "--host" => o.host = val()?,
                "--port" => o.port = val()?,
                "--database-uri" => o.database_uri = Some(val()?),
                "--pool-size" => o.pool_size = num("--pool-size", &val()?)?,
                "--cron-interval" => o.cron_interval = num("--cron-interval", &val()?)?,
                "--ttl-sweep-interval" => o.ttl_sweep_interval = num("--ttl-sweep-interval", &val()?)?,
                "--max-body-bytes" => o.max_body_bytes = num("--max-body-bytes", &val()?)?,
                "--shutdown-grace" => o.shutdown_grace = num("--shutdown-grace", &val()?)?,
                "--webhook-allow-loopback" => o.webhook_allow_loopback = true,
                "--log-format" => o.log_format = val()?,
                _ => return Err(format!("unknown argument {a:?}")),
            }
        }
        Ok(o)
    }
}

fn init_logging(format: &str) {
    use std::io::IsTerminal;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(std::io::stderr().is_terminal());
    let _ = if format == "json" { builder.json().try_init() } else { builder.try_init() };
}

/// Build the server configuration for `graphs` from `o` (Postgres when `database_uri` is set).
pub async fn config(graphs: GraphRegistry, o: &LaunchOptions) -> Result<ServerConfig, String> {
    let mut cfg = match &o.database_uri {
        None => ServerConfig::in_memory(graphs),
        #[cfg(feature = "postgres")]
        Some(uri) => ServerConfig::postgres(graphs, uri, o.pool_size).await.map_err(|e| format!("postgres setup failed: {e}"))?,
        #[cfg(not(feature = "postgres"))]
        Some(_) => return Err("built without the `postgres` feature".into()),
    };
    cfg.settings.cron_interval = Duration::from_secs_f64(o.cron_interval.max(0.05));
    cfg.settings.ttl_sweep_interval = Duration::from_secs_f64(o.ttl_sweep_interval.max(0.05));
    cfg.settings.max_body_bytes = o.max_body_bytes;
    cfg.settings.shutdown_grace = Duration::from_secs_f64(o.shutdown_grace.max(0.0));
    cfg.settings.webhooks.allow_loopback = o.webhook_allow_loopback;
    cfg.settings.max_drains = crate::state::max_drains()?;
    cfg.settings.thread_history_max_state_bytes = crate::state::thread_history_max_state_bytes()?;
    Ok(cfg)
}

/// What a generated server registers in code: graphs (with descriptions), and the code parts
/// of `quantum-agent.json` — `auth.path`, `encryption.path`, `http.app`, `store.index.embed` as a
/// function, `checkpointer.path` / `store.path` (custom backends).
#[derive(Default)]
pub struct Setup {
    pub graphs: GraphRegistry,
    pub auth: Option<crate::auth::Auth>,
    pub encryption: Option<crate::encryption::Encryption>,
    pub routes: Option<axum::Router>,
    pub embeddings: Option<Arc<dyn quantum_agent::store::base::Embeddings>>,
    pub checkpointer: Option<crate::backends::Loader<dyn quantum_agent::checkpoint::base::BaseCheckpointSaver>>,
    pub store: Option<crate::backends::Loader<dyn quantum_agent::store::base::BaseStore>>,
}

impl Setup {
    /// [`register_graph`].
    pub fn graph<F, T>(&mut self, graph_id: &str, build: F) -> Result<(), String>
    where
        F: Fn() -> T + Send + Sync + 'static,
        T: IntoServedGraph,
    {
        register_graph(&mut self.graphs, graph_id, build)
    }

    /// A graph's `description` (its default assistant's).
    pub fn describe(&mut self, graph_id: &str, description: &str) {
        self.graphs.set_description(graph_id, description);
    }

    /// `auth.path`: the custom auth.
    pub fn auth(&mut self, auth: crate::auth::Auth) {
        self.auth = Some(auth);
    }

    /// `encryption.path`: custom at-rest encryption.
    pub fn encryption(&mut self, enc: crate::encryption::Encryption) {
        self.encryption = Some(enc);
    }

    /// `http.app`: custom routes merged with the API.
    pub fn routes(&mut self, r: axum::Router) {
        self.routes = Some(r);
    }

    /// `checkpointer.path`: a custom checkpointer used instead of the built-in one (see
    /// [`crate::backends`] for what the function may return).
    pub fn checkpointer<M>(&mut self, c: impl crate::backends::IntoCheckpointer<M>) {
        self.checkpointer = Some(c.into_loader());
    }

    /// `store.path`: a custom long-term store used instead of the built-in one.
    pub fn store<M>(&mut self, st: impl crate::backends::IntoStore<M>) {
        self.store = Some(st.into_loader());
    }

    /// `store.index.embed` as a function.
    pub fn embeddings(&mut self, e: impl quantum_agent::store::base::Embeddings + 'static) {
        self.embeddings = Some(Arc::new(e));
    }
}

fn env_json(key: &str) -> Result<Option<serde_json::Value>, String> {
    match std::env::var(key).ok().filter(|v| !v.is_empty() && v != "null") {
        None => Ok(None),
        Some(raw) => serde_json::from_str(&raw).map(Some).map_err(|e| format!("{key}: invalid JSON: {e}")),
    }
}

/// The server configuration of a [`Setup`] with the options and the JSON settings of the
/// environment.
pub async fn config_with(setup: Setup, o: &LaunchOptions) -> Result<ServerConfig, String> {
    let store = match env_json("QUANTUM_AGENT_STORE")? {
        Some(v) => crate::embeddings::StoreOptions::from_json(&v, setup.embeddings.clone())?,
        None => crate::embeddings::StoreOptions::default(),
    };
    let mut cfg = match &o.database_uri {
        None => ServerConfig::in_memory_with_store(setup.graphs, store),
        #[cfg(feature = "postgres")]
        Some(uri) => ServerConfig::postgres_with_store(setup.graphs, uri, o.pool_size, store).await.map_err(|e| format!("postgres setup failed: {e}"))?,
        #[cfg(not(feature = "postgres"))]
        Some(_) => return Err("built without the `postgres` feature".into()),
    };
    // custom backends replace the built-in checkpointer / store; records stay in the runtime
    let cp_cfg = env_json("QUANTUM_AGENT_CHECKPOINTER")?;
    let named = |v: &Option<serde_json::Value>| v.as_ref().is_some_and(|v| v.get("path").is_some_and(|p| !p.is_null()));
    match setup.checkpointer {
        Some(load) => {
            let c = load.await?;
            tracing::info!("using a custom checkpointer (checkpointer.path)");
            cfg.set_checkpointer(quantum_agent::checkpoint::base::Saver::from_base(c));
        }
        None if named(&cp_cfg) => return Err("QUANTUM_AGENT_CHECKPOINTER names a checkpointer but none is registered in this server (Setup::checkpointer)".into()),
        None => {}
    }
    let store_cfg = env_json("QUANTUM_AGENT_STORE")?;
    match setup.store {
        Some(load) => {
            let st = load.await?;
            tracing::info!("using a custom store (store.path); the built-in index and TTL do not apply");
            cfg.set_store(quantum_agent::store::base::Store::from_arc(st));
        }
        None if named(&store_cfg) => return Err("QUANTUM_AGENT_STORE names a store but none is registered in this server (Setup::store)".into()),
        None => {}
    }
    cfg.settings.cron_interval = Duration::from_secs_f64(o.cron_interval.max(0.05));
    cfg.settings.ttl_sweep_interval = Duration::from_secs_f64(o.ttl_sweep_interval.max(0.05));
    cfg.settings.max_body_bytes = o.max_body_bytes;
    cfg.settings.shutdown_grace = Duration::from_secs_f64(o.shutdown_grace.max(0.0));
    if let Ok(n) = std::env::var("BG_JOB_MAX_RETRIES") {
        cfg.settings.max_retries = num("BG_JOB_MAX_RETRIES", &n)?;
    }
    cfg.settings.max_drains = crate::state::max_drains()?;
    cfg.settings.thread_history_max_state_bytes = crate::state::thread_history_max_state_bytes()?;
    if let Some(w) = env_json("QUANTUM_AGENT_WEBHOOKS")? {
        cfg.settings.webhooks = crate::webhook::WebhookPolicy::from_json(&w)?;
    }
    if o.webhook_allow_loopback {
        cfg.settings.webhooks.allow_loopback = true;
    }
    if let Some(h) = env_json("QUANTUM_AGENT_HTTP")? {
        cfg.http.options = crate::http::HttpOptions::from_json(&h)?;
        cfg.settings.webhooks.disabled = cfg.http.options.disable_webhooks;
    } else if let Ok(p) = std::env::var("MOUNT_PREFIX") {
        cfg.http.options = crate::http::HttpOptions::from_json(&serde_json::json!({"mount_prefix": p}))?;
    }
    cfg.http.app = setup.routes;
    if let Some(c) = cp_cfg {
        let c = crate::embeddings::CheckpointerOptions::from_json(&c)?;
        cfg.settings.default_thread_ttl = c.default_ttl;
        if let Some(i) = c.sweep_interval {
            cfg.settings.ttl_sweep_interval = i;
        }
    }
    let auth_cfg = env_json("QUANTUM_AGENT_AUTH")?;
    match (setup.auth, &auth_cfg) {
        (Some(mut a), cfg_json) => {
            if let Some(v) = cfg_json {
                a.disable_studio_auth = v.get("disable_studio_auth").and_then(serde_json::Value::as_bool).unwrap_or(false);
                if let Some(c) = v.get("cache") {
                    a.cache = crate::auth::AuthCache::from_json(c)?.map(Arc::new);
                }
            }
            if !a.has_authenticate() {
                return Err("Auth instance has no @auth.authenticate handler (Auth::authenticate)".into());
            }
            cfg.auth = Some(a);
        }
        (None, Some(v)) if v.get("path").is_some_and(|p| !p.is_null()) => {
            return Err("QUANTUM_AGENT_AUTH names an auth handler but none is registered in this server (Setup::auth)".into());
        }
        // an `auth` block needs its handler, as upstream's (which fails to start without `path`)
        (None, Some(_)) => {
            return Err("Custom Auth object not found at path: None. Check that the path is correct and the file is available.".into());
        }
        (None, _) => {}
    }
    match (setup.encryption, env_json("QUANTUM_AGENT_ENCRYPTION")?) {
        (Some(e), _) => cfg.encryption = Some(Arc::new(e)),
        (None, Some(v)) if v.get("path").is_some_and(|p| !p.is_null()) => {
            return Err("QUANTUM_AGENT_ENCRYPTION names an encryption handler but none is registered in this server (Setup::encryption)".into());
        }
        (None, _) => {}
    }
    cfg.ui = crate::ui::UiConfig::from_env();
    Ok(cfg)
}

/// Register graphs, then serve until SIGINT/SIGTERM.
pub async fn run(register: impl FnOnce(&mut GraphRegistry) -> Result<(), String>, o: LaunchOptions) -> Result<(), String> {
    run_with(
        |s: &mut Setup| register(&mut s.graphs),
        o,
    )
    .await
}

/// Set up graphs and code settings, then serve until SIGINT/SIGTERM.
pub async fn run_with(setup: impl FnOnce(&mut Setup) -> Result<(), String>, o: LaunchOptions) -> Result<(), String> {
    run_mode(setup, o, false).await
}

/// [`run_with`], or with `worker` the run-executing worker of the split mode (upstream's
/// `queue_entrypoint.sh`: [`crate::serve_worker`] — runs only, `/ok` and `/metrics`).
pub async fn run_mode(setup: impl FnOnce(&mut Setup) -> Result<(), String>, o: LaunchOptions, worker: bool) -> Result<(), String> {
    let mut s = Setup::default();
    setup(&mut s)?;
    let cfg = config_with(s, &o).await?.prepare();
    note_license_key();
    tracing::info!(persistence = if o.database_uri.is_some() { "postgres" } else { "memory" }, mode = if worker { "worker" } else { "api" }, "configured");
    if worker {
        return crate::serve_worker(cfg, &format!("{}:{}", o.host, o.port)).await.map_err(|e| format!("server error: {e}"));
    }
    // `quantum-agent dev`: in-memory state kept across restarts
    let persister = match std::env::var("QUANTUM_AGENT_DEV_STATE") {
        Ok(p) if !p.is_empty() && o.database_uri.is_none() => {
            let backends = cfg.persistence();
            Some(crate::devstate::Persister::start(p.into(), cfg.meta.clone(), backends.owned_saver().cloned(), backends.owned_store().cloned()).await)
        }
        _ => None,
    };
    let r = crate::serve(cfg, &format!("{}:{}", o.host, o.port)).await.map_err(|e| format!("server error: {e}"));
    if let Some(p) = persister {
        p.finish().await;
    }
    r
}

/// Upstream's licensed runtime checks `LANGGRAPH_CLOUD_LICENSE_KEY` (and reports usage); this
/// server is a separate implementation: the key is accepted, so upstream-style env files and
/// compose files work unchanged, and never used or sent anywhere.
pub fn note_license_key() {
    if std::env::var("LANGGRAPH_CLOUD_LICENSE_KEY").is_ok_and(|v| !v.is_empty()) {
        tracing::info!("LANGGRAPH_CLOUD_LICENSE_KEY is set but not used (no license check or usage reporting in this server)");
    }
}

/// `QUANTUM_AGENT_DEBUG_PTRACER=<pid>` (`quantum-agent dev --debug-port`): let that process (the CLI's
/// `gdbserver --multi`) attach to this one, which Yama's `ptrace_scope` 1 otherwise refuses for a
/// process that is not an ancestor.
fn allow_debugger() {
    #[cfg(target_os = "linux")]
    if let Some(pid) = std::env::var("QUANTUM_AGENT_DEBUG_PTRACER").ok().and_then(|p| p.parse::<i32>().ok()).and_then(rustix::process::Pid::from_raw)
        && let Err(e) = rustix::process::set_ptracer(rustix::process::PTracer::ProcessID(pid))
    {
        tracing::warn!(error = %e, "PR_SET_PTRACER failed; the debugger may not be able to attach");
    }
}

/// `GET http://127.0.0.1:$PORT/ok`.
async fn healthcheck() -> bool {
    let url = format!("http://127.0.0.1:{}/ok", env_or("PORT", "2024"));
    let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap_or_default();
    matches!(client.get(url).send().await, Ok(r) if r.status().is_success())
}

/// The whole `main` of a generated server: parse options, register graphs, serve (or answer
/// `healthcheck`). Exits the process with 1 on errors and 2 on bad arguments.
pub fn main(register: impl FnOnce(&mut GraphRegistry) -> Result<(), String>) {
    main_with(|s: &mut Setup| register(&mut s.graphs))
}

/// [`main`] with a [`Setup`] (auth, encryption, custom routes, embeddings, descriptions).
pub fn main_with(setup: impl FnOnce(&mut Setup) -> Result<(), String>) {
    quantum_agent::malloc::tune();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    if args.first().map(String::as_str) == Some("healthcheck") {
        std::process::exit(if rt.block_on(healthcheck()) { 0 } else { 1 });
    }
    // `<server> worker [options]`: the split mode's queue worker
    // (upstream: the same image, `queue_entrypoint.sh`, for the Helm chart's `queue` deployment)
    let worker = args.first().map(String::as_str) == Some("worker");
    if worker {
        args.remove(0);
    }
    let o = match LaunchOptions::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    init_logging(&o.log_format);
    allow_debugger();
    if let Err(e) = rt.block_on(run_mode(setup, o, worker)) {
        tracing::error!(error = %e, "server failed");
        std::process::exit(1);
    }
    tracing::info!("stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhooks_config_controls_loopback() {
        assert!(webhooks_allow_loopback(r#"{"url": {"disable_loopback": false}}"#));
        assert!(!webhooks_allow_loopback(r#"{"url": {"disable_loopback": true}}"#));
        assert!(!webhooks_allow_loopback(r#"{}"#));
        assert!(!webhooks_allow_loopback("not json"));
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn pool_default_is_upstreams() {
        // upstream `LANGGRAPH_POSTGRES_POOL_MAX_SIZE` default (langgraph_api/config/__init__.py)
        assert_eq!(POOL_MAX_SIZE_DEFAULT, 150);
        if ["QUANTUM_AGENT_POSTGRES_POOL_MAX_SIZE", "QUANTUM_AGENT_POOL_SIZE"].iter().all(|k| std::env::var_os(k).is_none()) {
            assert_eq!(LaunchOptions::parse(Vec::<String>::new()).unwrap().pool_size, 150);
        }
        assert_eq!(LaunchOptions::parse(["--pool-size".to_string(), "7".to_string()]).unwrap().pool_size, 7);
        if std::env::var_os("QUANTUM_AGENT_PG_PIPELINE_CONNECTIONS").is_none() {
            assert_eq!(crate::pg::pipelined_connections(150), 10);
            assert_eq!(crate::pg::pipelined_connections(3), 3);
            assert_eq!(crate::pg::pipelined_connections(0), 1);
        }
    }
}
