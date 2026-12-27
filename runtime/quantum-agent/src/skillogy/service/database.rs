//! Neo4j access for the service, behind a trait that tests can replace.

use std::time::{Duration, Instant};

use neo4rs::{BoltType, ConfigBuilder, Error, Graph, Query, Row, Txn, query};
use quantum_agent_harness::agents::Fut;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};

use crate::python_tool::python_error;

/// Limit of one query that an agent waits for.
pub(super) const RUNTIME_TIMEOUT: Duration = Duration::from_secs(5);

/// The error kind of a failure that the Neo4j server reported.
const SERVER_ERROR: &str = "Neo4jError";
/// The error kind of a connection or protocol failure.
const DRIVER_ERROR: &str = "DriverError";

pub(super) fn is_server_error(error: &Fail) -> bool {
    matches!(error, Fail::Py(SERVER_ERROR, _))
}

/// What a statement is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Access {
    /// A read for an agent, with the runtime limit.
    Runtime,
    Read,
    Write,
}

/// One Cypher statement, its parameters and the columns to give back.
#[derive(Clone, Debug)]
pub(super) struct Statement {
    pub cypher: String,
    pub params: Map<String, Value>,
    pub columns: &'static [&'static str],
}

impl Statement {
    /// `params` must be a JSON object.
    pub fn new(cypher: impl Into<String>, params: Value, columns: &'static [&'static str]) -> Self {
        let params = match params {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        Self {
            cypher: cypher.into(),
            params,
            columns,
        }
    }
}

/// A result row. The keys are in the order of `Statement::columns`.
pub(super) type Record = Map<String, Value>;
pub(super) type Records = Result<Vec<Record>, Fail>;

pub(super) trait Transaction: Send {
    fn run(&mut self, statement: Statement) -> Fut<'_, Records>;
    fn commit(self: Box<Self>) -> Fut<'static, Result<(), Fail>>;
    fn rollback(self: Box<Self>) -> Fut<'static, Result<(), Fail>>;
}

pub(super) trait Database: Send + Sync {
    fn run(&self, access: Access, statement: Statement) -> Fut<'_, Records>;
    /// Starts a transaction that fails after `limit`.
    fn begin(&self, limit: Duration) -> Fut<'_, Result<Box<dyn Transaction>, Fail>>;
}

pub(super) struct Neo4jConfig {
    pub uri: String,
    pub user: String,
    pub password: String,
    pub database: String,
}

/// neo4rs 0.8 can send neither an access mode nor a transaction limit. The
/// service therefore only runs its own fixed statements, and it stops waiting
/// at the limit itself.
pub(super) struct Neo4j {
    graph: Graph,
}

fn failure(error: Error) -> Fail {
    match &error {
        Error::Neo4j(server) => python_error(
            SERVER_ERROR,
            format!(
                "{{code: {}}} {{message: {}}}",
                server.code(),
                server.message()
            ),
        ),
        // neo4rs reports a failure during a result stream only as debug text.
        Error::UnexpectedMessage(text) if text.contains("Failure") => {
            python_error(SERVER_ERROR, text)
        }
        other => python_error(DRIVER_ERROR, other.to_string()),
    }
}

fn prepared(statement: Statement) -> Result<Query, Fail> {
    let params = statement
        .params
        .into_iter()
        .map(|(name, value)| Ok((name, BoltType::try_from(value).map_err(failure)?)))
        .collect::<Result<Vec<_>, Fail>>()?;
    Ok(query(&statement.cypher).params(params))
}

fn record(row: &Row, columns: &[&str]) -> Result<Record, Fail> {
    let column = |name: &&str| {
        let value = row
            .get::<Value>(name)
            .map_err(|error| python_error(DRIVER_ERROR, format!("{name}: {error}")))?;
        Ok(((*name).to_owned(), value))
    };
    columns.iter().map(column).collect()
}

async fn fetch(graph: Graph, statement: Statement) -> Records {
    let columns = statement.columns;
    let mut stream = graph.execute(prepared(statement)?).await.map_err(failure)?;
    let mut records = Vec::new();
    while let Some(row) = stream.next().await.map_err(failure)? {
        records.push(record(&row, columns)?);
    }
    Ok(records)
}

impl Neo4j {
    /// Prepares the connection pool. The first query opens a connection.
    pub async fn new(config: Neo4jConfig) -> Result<Self, Fail> {
        let config = ConfigBuilder::default()
            .uri(config.uri)
            .user(config.user)
            .password(config.password)
            .db(config.database)
            .build()
            .map_err(failure)?;
        let graph = Graph::connect(config).await.map_err(failure)?;
        Ok(Self { graph })
    }

    /// Waits up to the runtime limit. The query itself goes on in its own task,
    /// so its connection returns to the pool with no unread reply.
    async fn fetch_in_time(&self, statement: Statement) -> Records {
        let task = tokio::spawn(fetch(self.graph.clone(), statement));
        match tokio::time::timeout(RUNTIME_TIMEOUT, task).await {
            Ok(Ok(records)) => records,
            Ok(Err(error)) => Err(python_error(DRIVER_ERROR, error.to_string())),
            Err(_) => Err(python_error(
                SERVER_ERROR,
                format!(
                    "the query did not finish in {} seconds",
                    RUNTIME_TIMEOUT.as_secs()
                ),
            )),
        }
    }
}

impl Database for Neo4j {
    fn run(&self, access: Access, statement: Statement) -> Fut<'_, Records> {
        Box::pin(async move {
            match access {
                Access::Runtime => self.fetch_in_time(statement).await,
                Access::Read | Access::Write => fetch(self.graph.clone(), statement).await,
            }
        })
    }

    fn begin(&self, limit: Duration) -> Fut<'_, Result<Box<dyn Transaction>, Fail>> {
        Box::pin(async move {
            let transaction = self.graph.start_txn().await.map_err(failure)?;
            let transaction = Neo4jTransaction {
                transaction,
                deadline: Instant::now() + limit,
                failed: false,
            };
            Ok(Box::new(transaction) as Box<dyn Transaction>)
        })
    }
}

/// The deadline is checked before each statement.
struct Neo4jTransaction {
    transaction: Txn,
    deadline: Instant,
    /// A statement failed, and with it the transaction. The server then takes
    /// no `ROLLBACK`; the pool resets the connection before its next use.
    failed: bool,
}

impl Neo4jTransaction {
    async fn fetch(&mut self, statement: Statement) -> Records {
        let columns = statement.columns;
        let query = prepared(statement)?;
        let mut stream = self.transaction.execute(query).await.map_err(failure)?;
        let mut records = Vec::new();
        while let Some(row) = stream
            .next(self.transaction.handle())
            .await
            .map_err(failure)?
        {
            records.push(record(&row, columns)?);
        }
        Ok(records)
    }
}

impl Transaction for Neo4jTransaction {
    fn run(&mut self, statement: Statement) -> Fut<'_, Records> {
        Box::pin(async move {
            if Instant::now() > self.deadline {
                return Err(python_error(SERVER_ERROR, "the transaction took too long"));
            }
            let records = self.fetch(statement).await;
            self.failed = records.is_err();
            records
        })
    }

    fn commit(self: Box<Self>) -> Fut<'static, Result<(), Fail>> {
        Box::pin(async move { self.transaction.commit().await.map_err(failure) })
    }

    fn rollback(self: Box<Self>) -> Fut<'static, Result<(), Fail>> {
        Box::pin(async move {
            if self.failed {
                return Ok(());
            }
            self.transaction.rollback().await.map_err(failure)
        })
    }
}
