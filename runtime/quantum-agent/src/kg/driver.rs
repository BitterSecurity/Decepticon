//! Neo4j access for the engagement graph.

use std::sync::{Arc, LazyLock};

use fancy_regex::Regex;
use neo4rs::{BoltType, ConfigBuilder, Graph, Txn, query};
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};
use tokio::sync::OnceCell;

use super::graph::KnowledgeGraph;
use crate::python_text::{regex, regex_error};
use crate::python_tool::python_error;
use crate::reporting::kg::{load_connected, rows};
use crate::research::kg_compat::health_connect_config;

/// Python `KGStoreConfigError`: required environment variables are missing.
pub const CONFIG_ERROR: &str = "KGStoreConfigError";
/// Python `KGStoreUnavailableError`: Neo4j is configured but not reachable.
pub const UNAVAILABLE_ERROR: &str = "KGStoreUnavailableError";
const WRITE_REFUSED: &str = "{neo4j_code: Neo.ClientError.Statement.AccessMode} {message: Writing in read access mode not allowed. Attempted write to neo4j} {gql_status: 50N42} {gql_status_description: error: general processing exception - unexpected error. Unexpected error has occurred. See debug log for details.}";

/// Fixed Cypher with its parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    pub cypher: String,
    pub params: Map<String, Value>,
}

impl Statement {
    pub fn new(cypher: String, params: Value) -> Self {
        let Value::Object(params) = params else {
            unreachable!("statement parameters are written as a JSON object");
        };
        Self { cypher, params }
    }
}

/// One Neo4j backend. Only [`super::store::KgClient`] checks scope, so new code
/// goes through the client and not through this trait.
pub trait KgStore: Send + Sync {
    /// Python `get_store()`: fails without configuration or a usable driver.
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>>;
    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>>;
    /// Runs one statement in a read transaction and returns its rows.
    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>>;
    /// Runs the statements in one write transaction and returns the rows of each.
    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<Vec<Vec<Value>>, Fail>>;
}

pub type Store = Arc<dyn KgStore>;

// ── Neo4j ───────────────────────────────────────────────────────────────────

#[derive(Default)]
pub struct Neo4jKgStore {
    graph: OnceCell<Graph>,
}

pub fn neo4j_store() -> Store {
    Arc::new(Neo4jKgStore::default())
}

fn driver_fail(error: impl ToString) -> Fail {
    let message = error.to_string();
    let kind = if message.starts_with("Neo4j error") {
        "ClientError"
    } else {
        "ServiceUnavailable"
    };
    python_error(kind, message)
}

fn bound(statement: &Statement) -> Result<neo4rs::Query, Fail> {
    let mut bound = query(&statement.cypher);
    for (name, value) in &statement.params {
        let value = BoltType::try_from(value.clone())
            .map_err(|error| python_error("ValueError", error.to_string()))?;
        bound = bound.param(name, value);
    }
    Ok(bound)
}

impl Neo4jKgStore {
    async fn graph(&self) -> Result<&Graph, Fail> {
        self.graph
            .get_or_try_init(|| async {
                let (uri, user, password, database) =
                    health_connect_config().map_err(|error| python_error(CONFIG_ERROR, error))?;
                let refused = |error: neo4rs::Error| {
                    python_error(
                        UNAVAILABLE_ERROR,
                        format!("failed to open Neo4j driver at {uri}: {error}"),
                    )
                };
                let config = ConfigBuilder::default()
                    .uri(uri.as_str())
                    .user(user)
                    .password(password)
                    .db(database)
                    .build()
                    .map_err(refused)?;
                Graph::connect(config).await.map_err(refused)
            })
            .await
    }

    async fn write_once(&self, transaction: &[Statement]) -> Result<Vec<Vec<Value>>, Fail> {
        let mut open = self.graph().await?.start_txn().await.map_err(driver_fail)?;
        let mut written = Vec::new();
        for statement in transaction {
            match run(&mut open, statement).await {
                Ok(rows) => written.push(rows),
                Err(error) => {
                    return Err(match open.rollback().await {
                        Ok(()) => error,
                        Err(rollback) => {
                            driver_fail(format!("{error:?}; rollback failed: {rollback}"))
                        }
                    });
                }
            }
        }
        open.commit().await.map_err(driver_fail)?;
        Ok(written)
    }
}

async fn run(open: &mut Txn, statement: &Statement) -> Result<Vec<Value>, Fail> {
    let mut stream = open.execute(bound(statement)?).await.map_err(driver_fail)?;
    let mut rows = Vec::new();
    while let Some(row) = stream.next(open.handle()).await.map_err(driver_fail)? {
        rows.push(row.to::<Value>().map_err(driver_fail)?);
    }
    Ok(rows)
}

/// Python runs reads in a read transaction, where Neo4j refuses writes. This
/// driver cannot open one, so the refusal is made here, on any writing clause
/// outside quoted text and names.
pub(crate) fn refuse_write(statement: &Statement) -> Result<(), Fail> {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
        regex(r#"(?s)'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|`[^`]*`|//[^\n]*|/\*.*?\*/"#)
    });
    static WRITES: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?i)(?<![.:$\w])(?:MERGE|CREATE|SET|DELETE|REMOVE|DROP|FOREACH|LOAD\s+CSV)\b(?!\s*:)",
        )
    });
    let clauses = QUOTED.replace_all(&statement.cypher, "''");
    if WRITES.is_match(clauses.as_ref()).map_err(regex_error)? {
        return Err(python_error("ClientError", WRITE_REFUSED));
    }
    Ok(())
}

/// Python's driver retries these on its own.
fn transient(error: &Fail) -> bool {
    matches!(error, Fail::Py(_, message) if message.contains("Neo.TransientError"))
}

impl KgStore for Neo4jKgStore {
    fn open<'a>(&'a self) -> Fut<'a, Result<(), Fail>> {
        Box::pin(async move { self.graph().await.map(|_| ()) })
    }

    fn load<'a>(&'a self, engagement: &'a str) -> Fut<'a, Result<KnowledgeGraph, Fail>> {
        Box::pin(async move {
            load_connected(self.graph().await?, engagement)
                .await
                .map_err(driver_fail)
        })
    }

    fn read(&self, statement: Statement) -> Fut<'_, Result<Vec<Value>, Fail>> {
        Box::pin(async move {
            refuse_write(&statement)?;
            rows(self.graph().await?, bound(&statement)?)
                .await
                .map_err(driver_fail)?
                .iter()
                .map(|row| row.to::<Value>().map_err(driver_fail))
                .collect()
        })
    }

    fn write(&self, transaction: Vec<Statement>) -> Fut<'_, Result<Vec<Vec<Value>>, Fail>> {
        Box::pin(async move {
            for retry in 0..6 {
                match self.write_once(&transaction).await {
                    Err(error) if transient(&error) => {
                        tokio::time::sleep(std::time::Duration::from_millis(25 << retry)).await;
                    }
                    finished => return finished,
                }
            }
            self.write_once(&transaction).await
        })
    }
}
