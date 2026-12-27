//! Skill queries over the graph: load, health, MoC summary, traversal, and the
//! reads and writes of the embedding backfill. Search is in `search`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64};

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::database::{Access, Database, Record, Statement};
use super::embeddings::Embedder;
use super::indexes::vector_names;
use crate::python_tool::python_error;

const MAX_ROWS: i64 = 200;
const EDGE_TYPES: [&str; 13] = [
    "IN_PHASE",
    "IMPLEMENTS",
    "TAGGED",
    "BELONGS_TO",
    "RELATED_TO",
    "HAS_TECHNIQUE",
    "HAS_SUBTECHNIQUE",
    "REQUIRES",
    "VALIDATED_BY",
    "COMPOSES_WITH",
    "SPECIALIZES",
    "ALTERNATIVE_TO",
    "CONFLICTS_WITH",
];

pub(super) struct Backend {
    pub(super) database: Arc<dyn Database>,
    pub(super) embedder: Embedder,
    /// The configured full-text analyzer, or nothing for the default.
    pub(super) analyzer: String,
    pub(super) fulltext_ready: AtomicBool,
    /// The dimension whose embeddings are complete; 0 for none.
    pub(super) vector_ready_dim: AtomicI64,
}

/// Skill path prefixes that a caller may see. Empty means no limit.
pub(super) type Prefixes<'a> = &'a [String];

fn under(path: Option<&str>, prefixes: Prefixes) -> bool {
    path.is_some_and(|path| prefixes.iter().any(|prefix| path.starts_with(prefix)))
}

impl Backend {
    pub fn new(database: Arc<dyn Database>, embedder: Embedder, analyzer: String) -> Self {
        Self {
            database,
            embedder,
            analyzer,
            fulltext_ready: AtomicBool::new(false),
            vector_ready_dim: AtomicI64::new(0),
        }
    }

    pub fn database(&self) -> &dyn Database {
        self.database.as_ref()
    }

    pub(super) async fn runtime(&self, statement: Statement) -> Result<Vec<Record>, Fail> {
        self.database.run(Access::Runtime, statement).await
    }

    /// One skill by exact path or exact name. The scope applies to the path of
    /// the skill that was found, so a name cannot reach past it.
    pub async fn load_skill(
        &self,
        target: &str,
        allowed: Prefixes<'_>,
    ) -> Result<Option<Map<String, Value>>, Fail> {
        let statement = Statement::new(
            "MATCH (s:Skill) WHERE s.path = $arg OR s.name = $arg \
             RETURN properties(s) AS props \
             ORDER BY CASE WHEN s.path = $arg THEN 0 ELSE 1 END \
             LIMIT 1",
            json!({"arg": target}),
            &["props"],
        );
        let found = self.runtime(statement).await?;
        let Some(Value::Object(mut props)) = found.first().map(|row| row["props"].clone()) else {
            return Ok(None);
        };
        let path = props.get("path").and_then(Value::as_str);
        if !allowed.is_empty() && !under(path, allowed) {
            return Ok(None);
        }
        // neo4rs gives properties in random order.
        props.sort_keys();
        Ok(Some(props))
    }

    /// The number of skills in the graph.
    pub async fn skill_count(&self) -> Result<i64, Fail> {
        let statement = Statement::new(
            "MATCH (s:Skill) RETURN count(s) AS skill_count",
            json!({}),
            &["skill_count"],
        );
        let rows = self.runtime(statement).await?;
        Ok(rows
            .first()
            .and_then(|row| row["skill_count"].as_i64())
            .unwrap_or(0))
    }

    pub async fn moc_summary(&self, phase: &str, limit: i64) -> Result<Vec<Record>, Fail> {
        let statement = Statement::new(
            "MATCH (m:MoC)-[:BELONGS_TO_PHASE]->(:Phase {name: $phase}) \
             RETURN m.name AS name, \x20      coalesce(m.description, '') AS description, \
             \x20      coalesce(m.parent_phase, $phase) AS parent_phase \
             ORDER BY name \
             LIMIT $limit",
            json!({"phase": phase, "limit": limit.clamp(1, 100)}),
            &["name", "description", "parent_phase"],
        );
        self.runtime(statement).await
    }

    /// Neighbours of a skill along the allowed edge types.
    ///
    /// Skills outside the scope are left out. Tags, techniques, tactics and
    /// MoCs stay, because they classify skills and hold no skill text.
    pub async fn traverse(
        &self,
        from_path: &str,
        edge_types: Option<&[String]>,
        depth: i64,
        allowed: Prefixes<'_>,
    ) -> Result<Vec<Value>, Fail> {
        if !allowed.is_empty() && !under(Some(from_path), allowed) {
            return Ok(Vec::new());
        }
        let types = match edge_types {
            Some(types) if !types.is_empty() => types.iter().map(String::as_str).collect(),
            _ => EDGE_TYPES.to_vec(),
        };
        if types.iter().any(|edge| !EDGE_TYPES.contains(edge)) {
            return Err(python_error(
                "ValueError",
                "traverse edge_types contains an unsupported relationship",
            ));
        }
        let (types, depth) = (types.join("|"), depth.clamp(1, 5));
        let cypher = format!(
            "MATCH (seed:Skill {{path: $from_path}}) \
             MATCH path = (seed)-[r:{types}*1..{depth}]-(neighbour) \
             RETURN labels(neighbour) AS labels, \
             \x20      coalesce(neighbour.name, neighbour.id, neighbour.path) AS key, \
             \x20      neighbour.path AS neighbour_path, \
             \x20      length(path) AS hop_depth, \
             \x20      [rel IN relationships(path) | type(rel)] AS edge_chain \
             LIMIT $cap"
        );
        let statement = Statement::new(
            cypher,
            json!({"from_path": from_path, "cap": MAX_ROWS}),
            &["labels", "key", "neighbour_path", "hop_depth", "edge_chain"],
        );
        let rows = self.runtime(statement).await?;
        let visible = |row: &&Record| {
            let is_skill = row["labels"]
                .as_array()
                .is_some_and(|labels| labels.contains(&json!("Skill")));
            allowed.is_empty() || !is_skill || under(row["neighbour_path"].as_str(), allowed)
        };
        Ok(rows.iter().filter(visible).map(neighbour).collect())
    }

    /// The text each skill is embedded from, and the hash of the text that
    /// gave its current embedding.
    pub async fn skills_for_embedding(&self, dim: i64) -> Result<Vec<Record>, Fail> {
        let (_, property) = vector_names(dim)?;
        let cypher = format!(
            "MATCH (s:Skill) \
             RETURN s.path AS path, s.name AS name, \
             \x20      coalesce(s.description, '') AS description, \
             \x20      coalesce(s.when_to_use, '') AS when_to_use, \
             \x20      s.embedding_input_sha256 AS embedding_input_sha256, \
             \x20      s.{property} IS NOT NULL AS embedded"
        );
        let columns = &[
            "path",
            "name",
            "description",
            "when_to_use",
            "embedding_input_sha256",
            "embedded",
        ];
        let statement = Statement::new(cypher, json!({}), columns);
        self.database.run(Access::Read, statement).await
    }

    /// Stores embeddings and gives the number of skills written. Each row has
    /// `path`, `vector` and `sha`.
    pub async fn write_embeddings(&self, rows: Vec<Value>, dim: i64) -> Result<i64, Fail> {
        let (_, property) = vector_names(dim)?;
        let statement = Statement::new(
            "UNWIND $rows AS row \
             MATCH (s:Skill {path: row.path}) \
             CALL db.create.setNodeVectorProperty(s, $property_name, row.vector) \
             SET s.embedding_input_sha256 = row.sha \
             RETURN count(s) AS written",
            json!({"rows": rows, "property_name": property}),
            &["written"],
        );
        let written = self.database.run(Access::Write, statement).await?;
        Ok(written
            .first()
            .and_then(|row| row["written"].as_i64())
            .unwrap_or(0))
    }
}

fn neighbour(row: &Record) -> Value {
    json!({
        "labels": row["labels"],
        "key": row["key"],
        "depth": row["hop_depth"],
        "edge_chain": row["edge_chain"],
    })
}
