use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;

use crate::internal::compose::{Compose, container_name};
use crate::internal::config::{self, Env};
use crate::internal::platform::go::{Command, Context, Error, Result, getenv};
use crate::internal::platform::gojson::{go_struct, marshal};
use crate::internal::platform::http::{HttpClient, Request};

const NEO4J_TIMEOUT: Duration = Duration::from_secs(20);
const NEO4J_REPLY: usize = 1 << 20;
const CURRENT_USER: &str = "SHOW CURRENT USER";

/// The databases of a stack that still has its old passwords.
pub trait Databases {
    fn up(&mut self, env: &mut Env) -> Result<()>;
    fn rotate_postgres(&mut self, password: &str) -> Result<()>;
    fn rotate_neo4j(&mut self, env: &Env, password: &str) -> Result<()>;
}

#[derive(Default)]
pub struct ComposeDatabases {
    /// The engine that started the databases.
    engine: String,
}

impl Databases for ComposeDatabases {
    fn up(&mut self, env: &mut Env) -> Result<()> {
        let mut compose = Compose::new();
        let started = compose.up_databases();
        compose.refresh_ports(env);
        self.engine = compose.runtime.container_bin().to_owned();
        started
    }

    /// The statement goes through standard input, which no process list shows.
    fn rotate_postgres(&mut self, password: &str) -> Result<()> {
        let container = container_name("postgres");
        let args = [
            "exec",
            "-i",
            &container,
            "psql",
            "-U",
            "decepticon",
            "-d",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
        ];
        let statement = format!("ALTER ROLE decepticon WITH PASSWORD '{password}';\n");
        Command::new(&self.engine, &args)
            .stdin_bytes(statement)
            .combined_output(&Context::background())
            .result
            .map_err(|err| err.wrap("psql failed"))
    }

    fn rotate_neo4j(&mut self, env: &Env, password: &str) -> Result<()> {
        rotate_neo4j_password(env, password)
    }
}

/// Sets the new password unless an interrupted upgrade already did.
pub(super) fn rotate_neo4j_password(env: &Env, new_password: &str) -> Result<()> {
    let port = match getenv("NEO4J_HTTP_PORT") {
        port if port.is_empty() => config::get(env, "NEO4J_HTTP_PORT", "7474"),
        port => port,
    };
    if !port
        .parse::<i64>()
        .is_ok_and(|port| (1..=65535).contains(&port))
    {
        return Err("invalid NEO4J_HTTP_PORT".into());
    }
    let endpoint = format!("http://127.0.0.1:{port}/db/system/tx/commit");
    let old_password = config::get(env, "NEO4J_PASSWORD", "decepticon-graph");
    let run = |password: &str, statement: &str, parameters: Option<Parameters<'_>>| {
        neo4j_statement(&endpoint, password, statement, parameters)
    };
    if run(new_password, CURRENT_USER, None)? {
        return Ok(());
    }
    if !run(&old_password, CURRENT_USER, None)? {
        return Err(
            "neither existing nor pending Neo4j password authenticates; migration state retained"
                .into(),
        );
    }
    let parameters = Parameters {
        new: new_password,
        old: &old_password,
    };
    let change = "ALTER CURRENT USER SET PASSWORD FROM $old TO $new";
    if !run(&old_password, change, Some(parameters))? {
        return Err("Neo4j rejected the existing password".into());
    }
    if !run(new_password, CURRENT_USER, None)? {
        return Err("Neo4j did not accept the upgraded password".into());
    }
    Ok(())
}

#[derive(Serialize)]
struct Transaction<'a> {
    statements: [Statement<'a>; 1],
}

#[derive(Serialize)]
struct Statement<'a> {
    parameters: Option<Parameters<'a>>,
    statement: &'a str,
}

#[derive(Serialize)]
pub(super) struct Parameters<'a> {
    new: &'a str,
    old: &'a str,
}

go_struct! {
    struct Neo4jReply {
        errors: Vec<Neo4jError> = "Errors", "errors";
    }
}

go_struct! {
    struct Neo4jError {
        code: String = "Code", "code";
    }
}

/// Returns `false` when Neo4j does not accept the password.
pub(super) fn neo4j_statement(
    endpoint: &str,
    password: &str,
    statement: &str,
    parameters: Option<Parameters<'_>>,
) -> Result<bool> {
    let statements = [Statement {
        parameters,
        statement,
    }];
    let body = marshal(&Transaction { statements })?;
    let login = STANDARD.encode(format!("neo4j:{password}"));
    let request = Request::post(endpoint, body)
        .header("Authorization", &format!("Basic {login}"))
        .header("Content-Type", "application/json");
    let client = HttpClient::new(NEO4J_TIMEOUT);
    let response = client.send(&Context::background(), &request, NEO4J_REPLY)?;
    if response.status == 401 {
        return Ok(false);
    }
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!("Neo4j returned HTTP {status}")));
    }
    let reply: Neo4jReply = response.decode()?;
    match reply.errors.first() {
        Some(error) => Err(Error::new(format!("Neo4j returned {}", error.code))),
        None => Ok(true),
    }
}
