//! Versioned schema changes of the engagement graph.
//!
//! Ports `kg_internal/migration_runner.py`. As in Python, nothing calls this at
//! start-up; the caller decides when to apply the schema.

use std::collections::HashSet;
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::store::{KgClient, SCHEMA_ENGAGEMENT};
use crate::python_file::{decode_utf8, os_fail, read_bytes, universal_newlines};
use crate::python_text::splitlines;
use crate::python_tool::{now_seconds, strip, truthy};
use crate::python_value::text;

const APPLIED: &str = "MATCH (m:MigrationLog) RETURN m.name AS name";

const LOG_APPLIED: &str = "MERGE (m:MigrationLog {name: $name}) \
ON CREATE SET m.applied_at = $now, m.cypher_sha = $sha,               \
m.engagement = $engagement";

/// One migration file: its name without `.cypher`, and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Migration {
    pub name: String,
    pub cypher: String,
}

macro_rules! embedded {
    ($($name:literal),+ $(,)?) => {
        [$((
            $name,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../packages/decepticon/decepticon/middleware/kg_internal/migrations/",
                $name,
                ".cypher"
            )),
        )),+]
    };
}

const EMBEDDED: [(&str, &str); 4] = embedded![
    "V001__initial_schema",
    "V002__engagement_composite_indexes_and_provenance",
    "V003__bloodhound_and_slither_schema",
    "V004__technology_node",
];

/// The migrations that Python ships, in order.
pub fn embedded() -> Vec<Migration> {
    let read = |(name, text): (&str, &str)| Migration {
        name: name.to_owned(),
        cypher: universal_newlines(text),
    };
    EMBEDDED.into_iter().map(read).collect()
}

/// The `V*.cypher` files of a directory in name order.
pub fn read_dir(dir: &Path) -> Result<Vec<Migration>, Fail> {
    let mut paths = Vec::new();
    // Python's `glob` finds nothing in a directory that is not there.
    if dir.is_dir() {
        for entry in std::fs::read_dir(dir).map_err(|error| os_fail(&error, dir))? {
            paths.push(entry.map_err(|error| os_fail(&error, dir))?.path());
        }
    }
    paths.sort();
    let mut migrations = Vec::new();
    for path in paths {
        let name = path.file_name().and_then(|name| name.to_str());
        let stem = name.and_then(|name| name.strip_suffix(".cypher"));
        if let Some(name) = stem.filter(|name| name.starts_with('V')) {
            migrations.push(Migration {
                name: name.to_owned(),
                cypher: universal_newlines(decode_utf8(&read_bytes(&path)?)?),
            });
        }
    }
    Ok(migrations)
}

/// The statements of a file without `--` comments. A `;` always ends one.
fn statements(cypher: &str) -> Vec<String> {
    let lines = splitlines(cypher).into_iter();
    let code: Vec<_> = lines
        .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
        .collect();
    let code = code.join("\n");
    let statements = code.split(';').map(strip);
    statements
        .filter(|statement| !statement.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The names of the migrations that the graph has recorded.
pub async fn list_applied(client: &KgClient) -> Result<HashSet<String>, Fail> {
    let rows = client
        .execute_read(APPLIED, json!({}), SCHEMA_ENGAGEMENT)
        .await?;
    let names = rows.iter().map(|row| &row["name"]);
    Ok(names.filter(|name| truthy(name)).map(text).collect())
}

/// Applies the migrations that the graph has not recorded and gives their names.
///
/// Every statement runs in its own transaction, so a failure leaves the earlier
/// ones in place and the migration unrecorded.
pub async fn apply_migrations(
    client: &KgClient,
    migrations: &[Migration],
) -> Result<Vec<String>, Fail> {
    if migrations.is_empty() {
        return Ok(Vec::new());
    }
    let applied = list_applied(client).await?;
    let mut added = Vec::new();
    for migration in migrations {
        if applied.contains(&migration.name) {
            continue;
        }
        for statement in statements(&migration.cypher) {
            client
                .execute_write(&statement, json!({}), SCHEMA_ENGAGEMENT)
                .await?;
        }
        let params = json!({
            "name": migration.name,
            "now": now_seconds() as i64,
            "sha": format!("{:x}", Sha256::digest(&migration.cypher)),
        });
        client
            .execute_write(LOG_APPLIED, params, SCHEMA_ENGAGEMENT)
            .await?;
        added.push(migration.name.clone());
    }
    Ok(added)
}
