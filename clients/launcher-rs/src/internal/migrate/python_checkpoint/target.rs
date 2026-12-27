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
const DATABASE_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = 'decepticon_quantum')";

/// The stack's Postgres and the database in it that takes the copy.
pub(super) struct Target {
    user: UserInfo,
    port: i64,
}

fn connect(ctx: &Context, uri: &str) -> Result<Connection> {
    Connection::open(ctx, &uri.parse().map_err(|err| failure(&err))?)
}

impl Target {
    pub(super) fn new(ctx: &Ctx) -> Result<Self> {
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
        Ok(Self { user, port })
    }

    fn uri_of(&self, port: i64, database: &str) -> String {
        format!("postgresql://{}@127.0.0.1:{port}/{database}", self.user)
    }

    /// The stack's own database, which always exists.
    fn admin(&self) -> String {
        self.uri_of(self.port, "litellm")
    }

    pub(super) fn uri(&self) -> String {
        self.uri_of(self.port, DATABASE)
    }

    /// The same for a container that shares the network of Postgres.
    pub(super) fn uri_in_container(&self) -> String {
        self.uri_of(5432, DATABASE)
    }

    pub(super) fn exists(&self) -> Result<bool> {
        let deadline = Context::background().with_timeout(Duration::from_secs(10));
        let connection = self.connect_admin(&deadline)?;
        let query = connection.client.query_one(DATABASE_EXISTS, &[]);
        let row = connection.wait(&deadline, query)?;
        row.try_get(0).map_err(|err| failure(&err))
    }

    /// Fails if the database exists.
    pub(super) fn create(&self) -> Result<()> {
        let deadline = Context::background().with_timeout(Duration::from_secs(30));
        let connection = self.connect_admin(&deadline)?;
        let create = format!("CREATE DATABASE {DATABASE}");
        let created = connection.wait(&deadline, connection.client.batch_execute(&create));
        created.map_err(|err| err.wrap(format!("create {DATABASE}")))
    }

    fn connect_admin(&self, deadline: &Context) -> Result<Connection> {
        connect(deadline, &self.admin()).map_err(|err| err.wrap("connect postgres"))
    }

    pub(super) fn start_postgres(&self, ctx: &Ctx) -> Result<()> {
        start_postgres(ctx, &self.admin())
    }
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
