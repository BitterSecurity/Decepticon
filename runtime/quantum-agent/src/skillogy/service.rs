//! The Skillogy REST service: skill search over a Neo4j graph.
//!
//! Port of `python -m decepticon.skillogy`. The service answers at once and
//! brings the graph up to date in the background.

mod app;
mod backend;
mod catalog_sync;
mod database;
mod embed_ingest;
mod embeddings;
mod indexes;
mod request;
mod search;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use quantum_agent_harness::prelude::Fail;
use tokio::net::TcpListener;

use crate::python_file::universal_newlines;
use crate::python_tool::{os_error, python_error};
use backend::Backend;
use catalog_sync::CatalogRelease;
use database::{Neo4j, Neo4jConfig};
use embeddings::Embedder;

/// Service settings. The defaults are the Compose names of the Python service.
pub struct Settings {
    port: u16,
    neo4j: Neo4jConfig,
    cypher_path: PathBuf,
    api_key: Option<String>,
    analyzer: String,
    embedder: Embedder,
}

impl Settings {
    pub fn from_env() -> Result<Self, Fail> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, Fail> {
        let text = |name: &str, default: &str| lookup(name).unwrap_or_else(|| default.to_owned());
        let port = text("SKILLOGY_REST_PORT", "9100");
        let port = port.trim().parse().map_err(|_| {
            python_error("ValueError", format!("invalid SKILLOGY_REST_PORT: {port}"))
        })?;
        Ok(Self {
            port,
            neo4j: Neo4jConfig {
                uri: text("SKILLOGY_NEO4J_URI", "bolt://neo4j:7687"),
                user: text("SKILLOGY_NEO4J_USER", "neo4j"),
                password: text("SKILLOGY_NEO4J_PASSWORD", "decepticon-graph"),
                database: text("SKILLOGY_NEO4J_DATABASE", "neo4j"),
            },
            cypher_path: text("SKILLOGY_CYPHER_PATH", "/app/skills.cypher").into(),
            api_key: lookup("SKILLOGY_API_KEY"),
            analyzer: text("DECEPTICON_SKILLOGY_FULLTEXT_ANALYZER", ""),
            embedder: Embedder::from_lookup(lookup),
        })
    }

    /// All interfaces, as in Python: the container is only on the private
    /// Compose network, and Compose publishes the port on 127.0.0.1.
    fn address(&self) -> SocketAddr {
        (Ipv4Addr::UNSPECIFIED, self.port).into()
    }
}

fn log(level: &str, message: impl std::fmt::Display) {
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    eprintln!("{time} {level} skillogy: {message}");
}

async fn reconcile_catalog(backend: &Backend, path: &std::path::Path) -> Result<(), Fail> {
    if !path.exists() {
        return Err(python_error(
            "FileNotFoundError",
            format!("bundled skills.cypher not found at {}", path.display()),
        ));
    }
    let text = universal_newlines(&std::fs::read_to_string(path).map_err(os_error)?);
    let release = CatalogRelease::from_cypher(&text)?;
    if !catalog_sync::reconcile(backend.database(), &release).await? {
        let digest = release.short_digest();
        log(
            "INFO",
            format!("bundled Skillogy catalog {digest} already current"),
        );
    }
    Ok(())
}

/// Brings the graph up to date: full-text index, catalog, then embeddings.
/// A step that fails is logged, and the next one still runs.
async fn ingest(backend: &Backend, path: &std::path::Path) {
    if let Err(error) = backend.ensure_fulltext_index().await {
        log(
            "ERROR",
            format!(
                "full-text index creation failed: {error} — find_skill will fall back to substring matching and under-retrieve multi-word queries"
            ),
        );
    }
    if let Err(error) = reconcile_catalog(backend, path).await {
        log(
            "ERROR",
            format!("bundled catalog reconciliation failed: {error}"),
        );
    }
    if let Err(error) = embed_ingest::ingest(backend).await {
        log(
            "ERROR",
            format!("embedding backfill failed: {error} — semantic find_skill unavailable"),
        );
    }
}

/// Runs the service until `shutdown` resolves.
pub async fn serve(
    settings: Settings,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Fail> {
    let address = settings.address();
    let database = Arc::new(Neo4j::new(settings.neo4j).await?);
    let backend = Arc::new(Backend::new(database, settings.embedder, settings.analyzer));
    let ingest_backend = backend.clone();
    let cypher_path = settings.cypher_path;
    let ingest = tokio::spawn(async move { ingest(&ingest_backend, &cypher_path).await });
    let listener = TcpListener::bind(address).await.map_err(os_error)?;
    log(
        "INFO",
        format!("Skillogy REST listening on http://{address}"),
    );
    let app = app::router(backend, settings.api_key);
    let served = axum::serve(listener, app).with_graceful_shutdown(shutdown);
    let result = served.await.map_err(os_error);
    ingest.abort();
    result
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
