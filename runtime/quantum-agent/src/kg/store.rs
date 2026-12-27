//! The engagement-scoped graph client of `middleware/kg_internal/store.py`.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::driver::{Statement, Store, neo4j_store};
use crate::python_tool::{python_error, truthy};
use crate::python_value::{int, python_repr, python_repr_str};
use crate::reporting::kg::valid_engagement;

/// The newest write of an engagement.
pub(crate) const REVISION: &str = "MATCH (n) WHERE n.engagement = $engagement \
RETURN coalesce(max(n.lastupdated), 0) AS rev";

const DELETE_STALE: &str = "MATCH (n) WHERE n.engagement = $engagement \
AND n.lastupdated < $cutoff \
WITH n LIMIT 1000 \
DETACH DELETE n \
RETURN count(n) AS deleted";

/// The label schema changes run under. They have no rows to scope.
pub(crate) const SCHEMA_ENGAGEMENT: &str = "schema";

fn value_error(message: impl Into<String>) -> Fail {
    python_error("ValueError", message)
}

/// Whether `name` is `[A-Z]` and then up to 63 characters that `rest` accepts.
fn identifier(name: &str, rest: fn(&u8) -> bool) -> bool {
    match name.as_bytes() {
        [first, others @ ..] => {
            first.is_ascii_uppercase() && others.len() <= 63 && others.iter().all(rest)
        }
        [] => false,
    }
}

/// A node label that is safe to write into Cypher, which takes no parameter there.
pub(crate) fn safe_label(kind: &Value) -> Result<String, Fail> {
    match kind.as_str() {
        Some(name) if identifier(name, u8::is_ascii_alphanumeric) => Ok(name.to_owned()),
        _ => Err(value_error(format!(
            "invalid node label {}; must match [A-Za-z][A-Za-z0-9]{{0,63}}",
            python_repr(kind)
        ))),
    }
}

/// A relationship type that is safe to write into Cypher.
pub(crate) fn safe_relation(kind: &Value) -> Result<String, Fail> {
    let rest = |byte: &u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_';
    match kind.as_str() {
        Some(name) if identifier(name, rest) => Ok(name.to_owned()),
        _ => Err(value_error(format!(
            "invalid edge type {}; must match [A-Z][A-Z0-9_]{{0,63}}",
            python_repr(kind)
        ))),
    }
}

pub(crate) fn check_engagement(engagement: &str) -> Result<(), Fail> {
    if engagement.is_empty() {
        return Err(value_error(
            "KGStore methods require a non-empty engagement label",
        ));
    }
    if !valid_engagement(engagement) {
        return Err(value_error(format!(
            "invalid engagement label {}; must match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}",
            python_repr_str(engagement)
        )));
    }
    Ok(())
}

/// Every statement but a schema change must bind the engagement itself.
fn check_scoped_cypher(cypher: &str, engagement: &str) -> Result<(), Fail> {
    if engagement != SCHEMA_ENGAGEMENT && !cypher.contains("$engagement") {
        return Err(value_error(
            "Neo4j query rejected: missing $engagement scope",
        ));
    }
    Ok(())
}

/// Checks a statement and fixes its engagement, whatever its parameters say.
fn scoped(mut statement: Statement, engagement: &str) -> Result<Statement, Fail> {
    check_engagement(engagement)?;
    check_scoped_cypher(&statement.cypher, engagement)?;
    statement
        .params
        .insert("engagement".into(), json!(engagement));
    Ok(statement)
}

/// Reads and writes one engagement at a time.
#[derive(Clone)]
pub struct KgClient {
    store: Store,
}

impl KgClient {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Reads the connection from the environment at the first query.
    pub fn from_env() -> Self {
        Self::new(neo4j_store())
    }

    /// Runs one statement in a read transaction.
    pub async fn execute_read(
        &self,
        cypher: &str,
        params: Value,
        engagement: &str,
    ) -> Result<Vec<Value>, Fail> {
        let statement = scoped(Statement::new(cypher.to_owned(), params), engagement)?;
        self.store.read(statement).await
    }

    /// Runs one statement in a write transaction, again after a deadlock.
    pub async fn execute_write(
        &self,
        cypher: &str,
        params: Value,
        engagement: &str,
    ) -> Result<Vec<Value>, Fail> {
        let statement = Statement::new(cypher.to_owned(), params);
        let written = self.transaction(vec![statement], engagement).await?;
        Ok(written.into_iter().flatten().collect())
    }

    /// Runs statements in one write transaction and gives the rows of each.
    pub(crate) async fn transaction(
        &self,
        statements: Vec<Statement>,
        engagement: &str,
    ) -> Result<Vec<Vec<Value>>, Fail> {
        let statements = statements.into_iter();
        let statements = statements.map(|statement| scoped(statement, engagement));
        self.store
            .write(statements.collect::<Result<_, _>>()?)
            .await
    }

    /// A token that changes when a node of the engagement is written.
    pub async fn revision(&self, engagement: &str) -> Result<String, Fail> {
        let rows = self.execute_read(REVISION, json!({}), engagement).await?;
        let newest = rows.first().map_or(Ok(0), |row| int(&row["rev"]))?;
        Ok(format!("rev-{engagement}-{newest}"))
    }

    /// Deletes up to 1000 nodes last written before `before_unix`.
    pub async fn delete_stale(&self, engagement: &str, before_unix: i64) -> Result<i64, Fail> {
        let params = json!({"cutoff": before_unix});
        let rows = self.execute_write(DELETE_STALE, params, engagement).await?;
        let deleted = rows.first().map(|row| &row["deleted"]);
        deleted.filter(|count| truthy(count)).map_or(Ok(0), int)
    }
}
