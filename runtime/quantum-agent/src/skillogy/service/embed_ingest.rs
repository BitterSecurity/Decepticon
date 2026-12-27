//! Embeds every skill whose text changed since the last start.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::backend::Backend;
use super::database::Record;
use super::embeddings::sha256;
use super::log;
use crate::python_tool::strip;

/// Small chunks, so that one failure loses little.
const CHUNK: usize = 64;

/// Counts of one backfill.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Stats {
    pub embedded: i64,
    pub skipped: i64,
    pub failed: i64,
}

struct Pending {
    path: Value,
    text: String,
    sha: String,
}

/// A skill is embedded from its name, description and triggers. The body is
/// long prose and would hide them.
fn embed_text(row: &Record) -> String {
    let parts = ["name", "description", "when_to_use"].map(|key| row[key].as_str().unwrap_or(""));
    let parts: Vec<_> = parts
        .into_iter()
        .map(strip)
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("\n")
}

/// The row as pending work, or `None` if it is unchanged or has no text. The
/// hash covers the model too, so a new model embeds everything again.
fn pending(row: &Record, model: &str) -> Option<Pending> {
    let text = embed_text(row);
    if text.is_empty() {
        return None;
    }
    let sha = sha256(&format!("{model}\n{text}"));
    let current = row["embedded"] == json!(true) && row["embedding_input_sha256"] == json!(sha);
    (!current).then(|| Pending {
        path: row["path"].clone(),
        text,
        sha,
    })
}

/// Creates the vector index and stores changed or missing embeddings. Semantic
/// search starts only if none failed.
pub(super) async fn ingest(backend: &Backend) -> Result<Stats, Fail> {
    let embedder = &backend.embedder;
    if !embedder.available() {
        log(
            "INFO",
            "skillogy embeddings unavailable (no usable proxy route); skipping vector ingest",
        );
        return Ok(Stats::default());
    }
    let dim = embedder.dimension();
    backend.ensure_vector_index(dim).await?;
    let rows = backend.skills_for_embedding(dim).await?;
    let work: Vec<_> = rows
        .iter()
        .filter_map(|row| pending(row, embedder.model()))
        .collect();
    let mut stats = Stats {
        skipped: count(rows.len() - work.len()),
        ..Stats::default()
    };
    for chunk in work.chunks(CHUNK) {
        let texts: Vec<_> = chunk.iter().map(|item| item.text.as_str()).collect();
        let vectors = embedder.embed_batch(&texts).await;
        let rows: Vec<_> = chunk
            .iter()
            .zip(vectors)
            .filter_map(|(item, vector)| {
                Some(json!({"path": item.path, "vector": vector?, "sha": item.sha}))
            })
            .collect();
        let written = match rows.is_empty() {
            true => 0,
            false => backend.write_embeddings(rows, dim).await?,
        };
        stats.embedded += written;
        stats.failed += count(chunk.len()) - written;
    }
    if stats.failed == 0 {
        backend.mark_vector_ready(dim);
    }
    log(
        "INFO",
        format!(
            "skillogy embedding ingest: {} embedded, {} unchanged, {} failed",
            stats.embedded, stats.skipped, stats.failed
        ),
    );
    Ok(stats)
}

fn count(length: usize) -> i64 {
    i64::try_from(length).unwrap_or(i64::MAX)
}
