//! Creates the Quantum server's database for the copied threads. An existing
//! database is never used or changed, not even one that a failed copy left.

use std::time::{Duration, Instant};

use super::engine;
use crate::internal::config;
use crate::internal::infracontrol::compose_project_name;
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{self, Command, Context, Error, Result, quote};
use crate::internal::platform::gourl::UserInfo;
use crate::internal::postgres::{Connection, failure};

const DATABASE: &str = "decepticon_quantum";
const TIMEOUT: Duration = Duration::from_secs(30);
const DATABASE_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'decepticon_quantum')";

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

/// The connection string of the new database.
pub(super) fn prepare(ctx: &Ctx) -> Result<String> {
    let (admin, database) = uris(ctx)?;
    start_postgres(ctx, &admin)?;
    let deadline = Context::background().with_timeout(TIMEOUT);
    let connection = connect(&deadline, &admin).map_err(|err| err.wrap("connect postgres"))?;
    let client = &connection.client;
    let row = connection.wait(&deadline, client.query_one(DATABASE_EXISTS, &[]))?;
    if row.try_get(0).map_err(|err| failure(&err))? {
        return Err(Error::new(format!(
            "{DATABASE} already exists; migration requires a new target database"
        )));
    }
    let create = format!("CREATE DATABASE {DATABASE}");
    let created = connection.wait(&deadline, client.batch_execute(&create));
    created.map_err(|err| err.wrap(format!("create {DATABASE}")))?;
    Ok(database)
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
