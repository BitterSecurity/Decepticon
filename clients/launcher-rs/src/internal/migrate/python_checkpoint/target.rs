//! Creates the Quantum server's database for the copied threads. An existing
//! database is never used or changed, not even one that a failed copy left.

use std::time::Duration;

use tokio_postgres::types::FromSql;

use super::postgres;
use crate::internal::config;
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{Context, Error, Result, quote};
use crate::internal::platform::gourl::UserInfo;
use crate::internal::postgres::{Connection, failure};

const DATABASE: &str = "decepticon_quantum";
const IS_FILLED: &str =
    "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_tables WHERE schemaname = 'public')";
const HAS_MARKER: &str = "SELECT to_regclass('public.decepticon_python_migration_receipt') IS NOT NULL OR to_regclass('public.decepticon_python_migration_intent') IS NOT NULL";
const CLUSTER: &str = "SELECT system_identifier::text FROM pg_control_system()";
const DATABASE_ID: &str = "SELECT COALESCE((SELECT oid::text FROM pg_database WHERE datname = 'decepticon_quantum'), 'absent')";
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

fn ask<T: for<'a> FromSql<'a>>(ctx: &Context, connection: &Connection, sql: &str) -> Result<T> {
    let row = connection.wait(ctx, connection.client.query_one(sql, &[]))?;
    row.try_get(0).map_err(|err| failure(&err))
}

/// Queries get this long in all.
fn deadline() -> Context {
    Context::background().with_timeout(Duration::from_secs(10))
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

    /// The target of a Postgres that runs. A failure starts with `purpose`.
    pub(super) fn started(ctx: &Ctx, purpose: &str) -> Result<Self> {
        let ready = |target: Self| target.start_postgres(ctx).map(|()| target);
        let target = Self::new(ctx).and_then(ready);
        target.map_err(|err| err.wrap(purpose))
    }

    pub(super) fn exists(&self) -> Result<bool> {
        let deadline = deadline();
        ask(&deadline, &self.connect_admin(&deadline)?, DATABASE_EXISTS)
    }

    /// Whether the database has tables, no matter whose.
    pub(super) fn is_filled(&self) -> Result<bool> {
        self.check(IS_FILLED, "inspect Quantum target tables")
    }

    /// Whether a copy was at least begun in the database.
    pub(super) fn has_marker(&self) -> Result<bool> {
        self.check(HAS_MARKER, "inspect Quantum migration marker")
    }

    /// Without the database the answer is no.
    fn check(&self, sql: &str, purpose: &str) -> Result<bool> {
        if !self.exists()? {
            return Ok(false);
        }
        let deadline = deadline();
        let connection = connect(&deadline, &self.uri());
        let connection = connection.map_err(|err| err.wrap("connect Quantum target"))?;
        ask(&deadline, &connection, sql).map_err(|err| err.wrap(purpose))
    }

    /// What tells this Postgres and its database apart from others.
    pub(super) fn identity(&self) -> Result<(String, String)> {
        let deadline = deadline();
        let connection = connect(&deadline, &self.admin());
        let connection =
            connection.map_err(|err| err.wrap("connect postgres for target identity"))?;
        let ask = |sql, purpose| {
            ask::<String>(&deadline, &connection, sql).map_err(|err| err.wrap(purpose))
        };
        Ok((
            ask(CLUSTER, "inspect Postgres system identity")?,
            ask(DATABASE_ID, "inspect Quantum database identity")?,
        ))
    }

    pub(super) fn storage_digest(&self, ctx: &Ctx) -> Result<String> {
        postgres::storage_digest(ctx, self.port)
    }

    /// Whether the installation has a database already. Unlike `started` it
    /// changes nothing, so that a fresh installation can be told apart.
    pub(super) fn has_state(&self, ctx: &Ctx) -> Result<bool> {
        Ok(is_ready(&self.admin()) || postgres::has_storage(ctx, self.port)?)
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
        postgres::start(ctx, self.port, &|| is_ready(&self.admin()))
    }
}

fn is_ready(admin: &str) -> bool {
    let ctx = Context::background().with_timeout(Duration::from_secs(2));
    connect(&ctx, admin).is_ok()
}
