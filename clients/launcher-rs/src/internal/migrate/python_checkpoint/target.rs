//! Prepares the Quantum server's database for the copied threads. A database
//! that holds data or is in use is left alone.

use std::time::{Duration, Instant};

use tokio_postgres::types::FromSqlOwned;

use super::engine;
use crate::internal::config;
use crate::internal::infracontrol::{compose_project_name, stack_name};
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{self, Command, Context, Error, Result, quote};
use crate::internal::platform::gourl::UserInfo;
use crate::internal::postgres::{Connection, failure};

const DATABASE: &str = "decepticon_quantum";
const TIMEOUT: Duration = Duration::from_secs(30);
const EMPTY_SCHEMA: &str = "DROP SCHEMA public CASCADE; CREATE SCHEMA public";
const DATABASE_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'decepticon_quantum')";
const TABLES: &str = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
/// The rows of every table but the server's own record of schema changes.
const ROWS: &str = r"SELECT COALESCE(sum((xpath('/row/n/text()', query_to_xml(format('select count(*) as n from %I.%I', schemaname, tablename), false, true, '')))[1]::text::int) FILTER (WHERE tablename NOT LIKE '%\_migrations' ESCAPE '\'), 0) FROM pg_tables WHERE schemaname = 'public'";
const SESSIONS: &str = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'";

/// The prepared database.
pub(super) struct Target {
    admin: String,
    pub(super) database: String,
    created: bool,
}

/// Connection strings of the stack's own database and of Quantum's.
fn uris(ctx: &Ctx) -> Result<(String, String)> {
    let port = config::get(ctx.env, "POSTGRES_PORT", "");
    let port = match port.trim() {
        "" => 5432,
        text => text
            .parse::<i64>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| Error::new(format!("invalid POSTGRES_PORT {}", quote(text))))?,
    };
    let password = config::get(ctx.env, "POSTGRES_PASSWORD", "decepticon");
    let user = UserInfo::new("decepticon", &password);
    let uri = |database: &str| format!("postgresql://{user}@127.0.0.1:{port}/{database}");
    Ok((uri("litellm"), uri(DATABASE)))
}

fn connect(ctx: &Context, uri: &str) -> Result<Connection> {
    Connection::open(ctx, &uri.parse().map_err(|err| failure(&err))?)
}

fn execute(ctx: &Context, connection: &Connection, sql: &str) -> Result<()> {
    connection.wait(ctx, connection.client.batch_execute(sql))
}

fn ask<T: FromSqlOwned>(ctx: &Context, connection: &Connection, sql: &str) -> Result<T> {
    let row = connection.wait(ctx, connection.client.query_one(sql, &[]))?;
    row.try_get(0).map_err(|err| failure(&err))
}

pub(super) fn prepare(ctx: &Ctx) -> Result<Target> {
    let (admin, database) = uris(ctx)?;
    start_postgres(ctx, &admin)?;
    let deadline = Context::background().with_timeout(TIMEOUT);
    let connection = connect(&deadline, &admin).map_err(|err| err.wrap("connect postgres"))?;
    let created = !ask::<bool>(&deadline, &connection, DATABASE_EXISTS)?;
    if created {
        execute(
            &deadline,
            &connection,
            &format!("CREATE DATABASE {DATABASE}"),
        )
        .map_err(|err| err.wrap(format!("create {DATABASE}")))?;
    }
    clear_unused(&deadline, &database)?;
    Ok(Target {
        admin,
        database,
        created,
    })
}

impl Target {
    /// Removes what a failed copy left. Before it, the database was empty.
    pub(super) fn roll_back(&self) -> Result<()> {
        let deadline = Context::background().with_timeout(TIMEOUT);
        let (uri, sql) = if self.created {
            let sql = format!("DROP DATABASE IF EXISTS {DATABASE}");
            (&self.admin, sql)
        } else {
            (&self.database, EMPTY_SCHEMA.to_string())
        };
        execute(&deadline, &connect(&deadline, uri)?, &sql)
    }
}

/// An earlier start may have left tables without rows. They would be in the way.
fn clear_unused(ctx: &Context, uri: &str) -> Result<()> {
    let connection = connect(ctx, uri)?;
    stop_writers(ctx, &connection)?;
    if ask::<i64>(ctx, &connection, TABLES)? == 0 {
        return Ok(());
    }
    if ask::<i64>(ctx, &connection, ROWS)? > 0 {
        return Err(Error::new(format!(
            "{DATABASE} already has data; originals were left unchanged"
        )));
    }
    execute(ctx, &connection, EMPTY_SCHEMA)
}

/// Stops the Quantum server if it uses the database, and waits until nobody does.
fn stop_writers(ctx: &Context, connection: &Connection) -> Result<()> {
    let in_use = || ask::<i64>(ctx, connection, SESSIONS).map(|sessions| sessions > 0);
    if !in_use()? {
        return Ok(());
    }
    if let Some(engine) = engine() {
        let name = match stack_name().as_str() {
            "" => "decepticon-langgraph".to_string(),
            stack => format!("decepticon-{stack}-langgraph"),
        };
        // A server that is not a container is waited for all the same.
        let _ = Command::new(engine, &["stop", &name]).run(&Context::background());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if !in_use()? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(Error::new(format!(
        "{DATABASE} has another session; originals were left unchanged"
    )))
}

fn is_ready(admin: &str) -> bool {
    let ctx = Context::background().with_timeout(Duration::from_secs(2));
    connect(&ctx, admin).is_ok()
}

fn start_postgres(ctx: &Ctx, admin: &str) -> Result<()> {
    if is_ready(admin) {
        return Ok(());
    }
    let engine = engine().ok_or_else(|| {
        Error::new("postgres is not reachable and no container runtime is available")
    })?;
    let project = compose_project_name();
    let container = format!("{project}-postgres");
    if Command::new(&engine, &["start", &container])
        .run(&Context::background())
        .is_err()
    {
        create_postgres(ctx, engine, &project)?;
    }
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        if is_ready(admin) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(Error::new("postgres did not become ready"))
}

fn create_postgres(ctx: &Ctx, engine: String, project: &str) -> Result<()> {
    let compose_file = ctx.home.join("docker-compose.yml");
    if !go::exists(&compose_file) {
        return Err(Error::new("postgres is not reachable"));
    }
    let (compose_file, env_file) = (
        compose_file.to_string_lossy(),
        ctx.env_path.to_string_lossy(),
    );
    let files = ["-f", &compose_file, "--env-file", &env_file];
    let args = [
        &["compose", "-p", project],
        &files[..],
        &["up", "-d", "postgres"],
    ]
    .concat();
    let output = Command::new(engine, &args)
        .dir(&ctx.home)
        .combined_output(&Context::background());
    output.result.map_err(|err| {
        let text = String::from_utf8_lossy(&output.stdout);
        Error::new(format!("start postgres: {err}: {}", text.trim()))
    })
}
