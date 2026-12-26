//! An HTTP server implementing the LangGraph Server API contract (as called by the official
//! `langgraph_sdk`) on top of QuantumAgent.
//!
//! - Graphs are served from a [`GraphRegistry`] (compiled graphs, or factories that recompile
//!   with run-level options); each graph gets a default assistant.
//! - Records (assistants, threads, runs, crons) live behind [`MetaStore`] (in memory, or
//!   Postgres with feature `postgres`); checkpoints in a [`quantum_agent::checkpoint::base::Saver`]; long-term memory
//!   in a [`quantum_agent::store::base::Store`].
//! - Runs execute on tokio tasks, one active run per thread; streams are SSE. A cron scheduler
//!   and a thread TTL sweeper run in the background.
//! - [`serve`] stops gracefully: on SIGINT/SIGTERM it stops accepting requests, asks running
//!   graphs to stop at their next step (they are requeued and continue after a restart) and
//!   waits up to `shutdown_grace` for them.
//!
//! Server binaries for graphs defined in code (what the `quantum-agent` CLI generates) call
//! [`launch::main`] with [`launch::register_graph`] for each graph.
//!
//! ```no_run
//! # async fn demo(graph: std::sync::Arc<quantum_agent::graph::Graph>) {
//! use quantum_agent_api::{GraphRegistry, ServerConfig, serve};
//! let mut graphs = GraphRegistry::new();
//! graphs.register("agent", graph);
//! serve(ServerConfig::in_memory(graphs), "127.0.0.1:2024").await.unwrap();
//! # }
//! ```

#![forbid(unsafe_code)]

pub mod a2a;
pub mod a2ui;
pub mod api;
pub mod auth;
pub mod backends;
pub mod cluster;
pub mod crons;
pub mod devstate;
pub mod embeddings;
pub mod encryption;
pub mod error;
pub mod event_streaming;
pub mod extract;
pub mod http;
pub mod jsonfmt;
pub mod launch;
pub mod loopback;
pub mod mcp;
pub mod mcp_calls;
pub mod mcp_elicitation;
pub mod mcp_forms;
pub mod meta;
pub mod metrics;
pub mod model;
#[cfg(feature = "postgres")]
pub mod pg;
#[cfg(feature = "profiling")]
pub mod profiling;
pub mod registry;
pub mod runs;
pub mod state;
pub mod supervise;
#[cfg(test)]
mod testing;
#[cfg(feature = "tls")]
pub mod tls;
pub mod ui;
pub mod webhook;

/// The HTTP framework the server is built on (custom routes are axum routers).
pub use axum;

use std::time::Duration;

pub use meta::{InMemoryMeta, MetaStore};
pub use registry::{CompileOverrides, GraphFactory, GraphRegistry};
pub use auth::{Auth, AuthContext, AuthError, AuthRequest, AuthUser, Handled, ReqAuth, Verdict};
pub use encryption::{Encryption, EncryptionContext};
pub use http::{HttpConfig, HttpOptions};
pub use state::{App, AppState, ServerConfig, Settings};

/// Build the router for a configuration (default assistants are created first). Background
/// loops are not started; see [`start_background`].
pub async fn app(cfg: ServerConfig) -> axum::Router {
    let (app, routes) = AppState::build(cfg).await;
    api::router(app, routes)
}

/// Requeue runs left by a previous process, and start the cron scheduler and the thread TTL
/// sweeper (both stop when `app.stop` turns true).
pub async fn start_background(app: &App) -> Vec<tokio::task::JoinHandle<()>> {
    start_background_with(app, true).await
}

/// [`start_background`], the cron scheduler only `with_crons`: the split mode's worker runs
/// none (upstream's `queue_entrypoint` starts its lifespan with `with_cron_scheduler=False`;
/// the API instances schedule the crons).
pub async fn start_background_with(app: &App, with_crons: bool) -> Vec<tokio::task::JoinHandle<()>> {
    // the database may be unreachable at this moment: retried until it answers
    let mut delay = Duration::from_millis(200);
    while let Err(e) = runs::recover(app).await {
        if *app.stop.borrow() {
            return Vec::new();
        }
        tracing::warn!(error = %e, "recovering runs failed; retrying");
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    // each loop is restarted if it panics, and reports a heartbeat (`/ok?check_db=1`)
    let supervised = |name: &'static str, period: Duration, f: fn(App, tokio::sync::watch::Receiver<bool>) -> futures::future::BoxFuture<'static, ()>| {
        let a = app.clone();
        supervise::spawn_supervised(app.loops.clone(), name, period, move || f(a.clone(), a.stop.subscribe()))
    };
    let mut tasks = vec![supervised("ttl_sweeper", app.settings.ttl_sweep_interval, |a, stop| {
        let every = a.settings.ttl_sweep_interval;
        Box::pin(ttl_sweeper(a, every, stop))
    })];
    if with_crons {
        tasks.push(supervised("cron_scheduler", app.settings.cron_interval, |a, stop| {
            let every = a.settings.cron_interval;
            Box::pin(crons::scheduler(a, every, stop))
        }));
    }
    if let Some(c) = &app.cluster {
        tasks.push(supervised("cluster", c.lease() / 3, |a, stop| Box::pin(runs::cluster_loop(a, stop))));
    }
    tasks
}

/// Delete (or prune to the latest checkpoint) the threads whose TTL ran out; threads with an
/// active run are left for the next sweep.
pub async fn sweep_expired_threads(app: &App) -> meta::DbResult<usize> {
    let at = chrono::Utc::now();
    let mut n = 0;
    for t in app.meta.thread_list().await? {
        let Some(ttl) = t.ttl.as_ref().filter(|ttl| ttl.expired(at)) else { continue };
        if app.meta.run_list(&t.thread_id).await?.iter().any(|r| r.status.is_active()) {
            continue;
        }
        if ttl.strategy == "keep_latest" {
            app.saver.prune(std::slice::from_ref(&t.thread_id), quantum_agent::checkpoint::base::PruneStrategy::KeepLatest).await?;
            app.meta
                .thread_modify(&t.thread_id, &mut |th: &mut model::Thread| {
                    if let Some(ttl) = &mut th.ttl {
                        ttl.refresh();
                    }
                })
                .await?;
        } else {
            runs::delete_thread_data(app, &t.thread_id).await?;
        }
        tracing::info!(thread_id = %t.thread_id, strategy = %ttl.strategy, "thread TTL expired");
        n += 1;
    }
    Ok(n)
}

async fn ttl_sweeper(app: App, every: Duration, mut stop: tokio::sync::watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = crate::state::stopped(&mut stop) => break,
        }
        match sweep_expired_threads(&app).await {
            Ok(_) => app.loops.beat("ttl_sweeper"),
            Err(e) => app.loops.failed("ttl_sweeper", e),
        }
    }
}

/// Resolves on SIGINT or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

/// The accept queue of the listening socket: uvicorn's default `--backlog` (2048), which
/// upstream's server runs with; the kernel caps it at `net.core.somaxconn` (4096 by default
/// since Linux 5.4). `tokio::net::TcpListener::bind` (mio 1.2) asks for std's 128; a burst of
/// connections beyond the queue is refused or retried by the clients (SYN retransmits, ~1 s),
/// which a load test reads as latency the server did not cause.
/// The langgraph-api version this server implements (`langgraph_api_version` on checkpoints, the
/// A2A agent card's `version`).
pub const UPSTREAM_API_VERSION: &str = "0.18.3";

pub const LISTEN_BACKLOG: u32 = 2048;

/// Bind `addr` (the first of its addresses that binds, as `TcpListener::bind`) with
/// `SO_REUSEADDR` and a [`LISTEN_BACKLOG`] accept queue.
pub async fn bind_listener(addr: &str) -> std::io::Result<tokio::net::TcpListener> {
    let mut last = None;
    for a in tokio::net::lookup_host(addr).await? {
        let sock = if a.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
        #[cfg(unix)]
        sock.set_reuseaddr(true)?;
        match sock.bind(a).and_then(|_| sock.listen(LISTEN_BACKLOG)) {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("could not resolve to any address: {addr}"))))
}

/// Serve on `addr` until `shutdown` resolves, then drain: running graphs stop at their next
/// step (requeued as pending) within `shutdown_grace`.
pub async fn serve_with_shutdown(cfg: ServerConfig, addr: &str, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
    let listener = bind_listener(addr).await?;
    let (app, routes) = AppState::build(cfg).await;
    let router = api::router(app.clone(), routes);
    // `get_client()` without a URL in hosted graphs, and relative webhooks, reach this router in
    // process: installed before the runs and webhook calls a previous process left are taken up
    loopback::install(&app, router.clone());
    let background = start_background(&app).await;
    tracing::info!(addr = %addr, graphs = app.graphs.ids().len(), "listening");
    crate::metrics::SERVER_STARTED.add(1);
    let stop = app.stop.clone();
    let signalled = async move {
        shutdown.await;
        tracing::info!("shutdown requested: draining runs");
        crate::metrics::SERVER_REQUESTED_TO_STOP.add(1);
        stop.send_replace(true);
    };
    // open streams end once their runs end; the server stops after the drain below
    // TCP_NODELAY: stream frames go out at once (not held by Nagle + delayed ACK)
    use axum::serve::ListenerExt;
    let listener = listener.tap_io(|tcp| {
        if let Err(e) = tcp.set_nodelay(true) {
            tracing::warn!(error = %e, "cannot set TCP_NODELAY");
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).with_graceful_shutdown(signalled).await });
    drain(&app, background, server).await
}

async fn drain(app: &App, background: Vec<tokio::task::JoinHandle<()>>, server: tokio::task::JoinHandle<std::io::Result<()>>) -> std::io::Result<()> {
    let mut stopped = app.stop.subscribe();
    state::stopped(&mut stopped).await;
    if tokio::time::timeout(app.settings.shutdown_grace, app.runs.settled()).await.is_err() {
        tracing::warn!(runs = app.runs.active().len(), "shutdown grace elapsed with runs executing or webhooks being called");
    }
    for b in background {
        b.abort();
    }
    match tokio::time::timeout(Duration::from_secs(5), server).await {
        Ok(Ok(r)) => r,
        _ => Ok(()),
    }
}

/// Serve on `addr` until SIGINT/SIGTERM.
pub async fn serve(cfg: ServerConfig, addr: &str) -> std::io::Result<()> {
    serve_with_shutdown(cfg, addr, shutdown_signal()).await
}

/// The worker-only entry point (upstream's `queue_entrypoint.sh`): a process that executes runs
/// (`N_JOBS_PER_WORKER` slots, the takeover and claim machinery shared with the API instances)
/// but serves no API — only `/ok` and `/metrics`, for the health check and autoscaling. The
/// router is the API one with the stateful routes removed; loopback is installed so hosted
/// graphs calling `get_client()` without a URL still reach it in process.
pub async fn serve_worker(cfg: ServerConfig, addr: &str) -> std::io::Result<()> {
    serve_worker_with_shutdown(cfg, addr, shutdown_signal()).await
}

/// [`serve_worker`] with a shutdown future (the drain of [`serve_with_shutdown`]).
pub async fn serve_worker_with_shutdown(cfg: ServerConfig, addr: &str, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
    let listener = bind_listener(addr).await?;
    let (app, routes) = AppState::build(cfg).await;
    let router = api::worker_router(app.clone(), routes);
    loopback::install(&app, router.clone());
    let background = start_background_with(&app, false).await;
    tracing::info!(addr = %addr, mode = "worker", graphs = app.graphs.ids().len(), "listening");
    crate::metrics::SERVER_STARTED.add(1);
    let stop = app.stop.clone();
    let signalled = async move {
        shutdown.await;
        tracing::info!("shutdown requested: draining runs");
        crate::metrics::SERVER_REQUESTED_TO_STOP.add(1);
        stop.send_replace(true);
    };
    use axum::serve::ListenerExt;
    let listener = listener.tap_io(|tcp| {
        if let Err(e) = tcp.set_nodelay(true) {
            tracing::warn!(error = %e, "cannot set TCP_NODELAY");
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).with_graceful_shutdown(signalled).await });
    drain(&app, background, server).await
}
