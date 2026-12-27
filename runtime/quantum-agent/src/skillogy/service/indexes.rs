//! Vector and full-text indexes over the skills.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::backend::Backend;
use super::database::{Access, Statement, is_server_error};
use super::log;
use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

pub(super) const FULLTEXT_INDEX: &str = "skill_text";
/// The skill texts are English, and one analyzer serves both sides of a search.
const DEFAULT_ANALYZER: &str = "english";

/// Index and property names of one embedding dimension. Each dimension has its
/// own, because `IF NOT EXISTS` never changes the dimension of an index.
pub(super) fn vector_names(dim: i64) -> Result<(String, String), Fail> {
    if dim <= 0 {
        let message = "embedding dimension must be positive";
        return Err(python_error("ValueError", message));
    }
    Ok((format!("skill_embedding_{dim}"), format!("embedding_{dim}")))
}

impl Backend {
    async fn write(&self, cypher: String, params: Value) -> Result<(), Fail> {
        let statement = Statement::new(cypher, params, &[]);
        self.database.run(Access::Write, statement).await.map(drop)
    }

    async fn await_index(&self, name: &str) -> Result<(), Fail> {
        self.write(
            "CALL db.awaitIndex($name, $timeout_seconds)".into(),
            json!({"name": name, "timeout_seconds": 300}),
        )
        .await
    }

    pub async fn ensure_vector_index(&self, dim: i64) -> Result<(), Fail> {
        self.vector_ready_dim.store(0, Ordering::SeqCst);
        let (index, property) = vector_names(dim)?;
        let cypher = format!(
            "CREATE VECTOR INDEX {index} IF NOT EXISTS \
             FOR (s:Skill) ON (s.{property}) \
             OPTIONS {{indexConfig: {{`vector.dimensions`: {dim}, \
             `vector.similarity_function`: 'cosine'}}}}"
        );
        self.write(cypher, json!({})).await?;
        self.await_index(&index).await
    }

    /// Turns semantic search on, after every skill of this dimension is embedded.
    pub fn mark_vector_ready(&self, dim: i64) {
        self.vector_ready_dim.store(dim, Ordering::SeqCst);
    }

    /// Creates the full-text index if it is absent. An existing index keeps its
    /// analyzer; a different configured one only gives a warning.
    pub async fn ensure_fulltext_index(&self) -> Result<(), Fail> {
        let analyzer = self.usable_analyzer().await?;
        if let Some(existing) = self.existing_analyzer().await? {
            if !analyzer.is_empty() && existing != analyzer {
                log(
                    "WARNING",
                    format!(
                        "full-text index '{FULLTEXT_INDEX}' already exists with analyzer {}, but {} is configured. CREATE ... IF NOT EXISTS matches on schema, not name, so this is a no-op. To apply it: DROP INDEX {FULLTEXT_INDEX} and restart.",
                        python_repr_str(&existing),
                        python_repr_str(&analyzer)
                    ),
                );
            }
        } else {
            self.create_fulltext_index(&analyzer).await?;
        }
        self.await_index(FULLTEXT_INDEX).await?;
        self.fulltext_ready.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn create_fulltext_index(&self, analyzer: &str) -> Result<(), Fail> {
        let options = if analyzer.is_empty() {
            String::new()
        } else {
            format!(" OPTIONS {{indexConfig: {{`fulltext.analyzer`: '{analyzer}'}}}}")
        };
        let cypher = format!(
            "CREATE FULLTEXT INDEX {FULLTEXT_INDEX} IF NOT EXISTS \
             FOR (s:Skill) ON EACH [s.name, s.description, s.when_to_use]{options}"
        );
        self.write(cypher, json!({})).await?;
        let shown = match analyzer {
            "" => "server default",
            name => name,
        };
        log(
            "INFO",
            format!("created full-text index '{FULLTEXT_INDEX}' (analyzer: {shown})"),
        );
        Ok(())
    }

    /// The configured analyzer, or nothing if the server does not offer it.
    async fn usable_analyzer(&self) -> Result<String, Fail> {
        let analyzer = match self.analyzer.trim() {
            "" => DEFAULT_ANALYZER,
            configured => configured,
        };
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
        if !analyzer.bytes().all(plain) {
            let message = "invalid DECEPTICON_SKILLOGY_FULLTEXT_ANALYZER";
            return Err(python_error("ValueError", message));
        }
        let available = self.available_analyzers().await?;
        if available.is_empty() || available.contains(analyzer) {
            return Ok(analyzer.to_owned());
        }
        let offered: Vec<_> = available.into_iter().collect();
        log(
            "WARNING",
            format!(
                "full-text analyzer {} is not offered by this Neo4j (available: {}); falling back to the server default",
                python_repr_str(analyzer),
                offered.join(", ")
            ),
        );
        Ok(String::new())
    }

    /// A server that cannot answer gives an empty set. Other failures count.
    async fn available_analyzers(&self) -> Result<BTreeSet<String>, Fail> {
        let statement = Statement::new(
            "CALL db.index.fulltext.listAvailableAnalyzers() YIELD analyzer RETURN analyzer",
            json!({}),
            &["analyzer"],
        );
        match self.database.run(Access::Read, statement).await {
            Ok(rows) => Ok(rows
                .iter()
                .filter_map(|row| row["analyzer"].as_str().map(str::to_owned))
                .collect()),
            Err(error) if is_server_error(&error) => Ok(BTreeSet::new()),
            Err(error) => Err(error),
        }
    }

    /// The analyzer of the existing index; `""` if the index names none.
    async fn existing_analyzer(&self) -> Result<Option<String>, Fail> {
        let statement = Statement::new(
            "SHOW INDEXES YIELD name, type, options \
             WHERE name = $name AND type = 'FULLTEXT' \
             RETURN options AS options",
            json!({"name": FULLTEXT_INDEX}),
            &["options"],
        );
        match self.database.run(Access::Read, statement).await {
            Ok(rows) => Ok(rows.first().map(|row| {
                let analyzer = &row["options"]["indexConfig"]["fulltext.analyzer"];
                analyzer.as_str().unwrap_or("").to_owned()
            })),
            Err(error) if is_server_error(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
