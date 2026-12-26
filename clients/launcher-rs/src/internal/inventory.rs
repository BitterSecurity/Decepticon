//! Remembers in the stack's Postgres which hosts passive discovery found for a
//! zone, so that later engagements can reuse them.
//!
//! It is best effort. On a first run the stack is not up yet, so [`open`]
//! fails and the caller goes on without an inventory. A default [`Store`] is
//! valid and does nothing.

use std::time::Duration;

use tokio::runtime::Runtime;
use tokio_postgres::{Client, NoTls};

use super::platform::go::{Context, Error, Result, quote};

const PING_TIMEOUT: Duration = Duration::from_secs(3);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS decepticon_asset_inventory (
    zone       text        NOT NULL,
    host       text        NOT NULL,
    source     text        NOT NULL DEFAULT 'passive',
    first_seen timestamptz NOT NULL DEFAULT now(),
    last_seen  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (zone, host)
)";

const UPSERT: &str = "
INSERT INTO decepticon_asset_inventory (zone, host, source)
VALUES ($1, $2, $3)
ON CONFLICT (zone, host) DO UPDATE SET last_seen = now(), source = EXCLUDED.source";

const LOOKUP: &str =
    "SELECT host FROM decepticon_asset_inventory WHERE zone = $1 ORDER BY last_seen DESC";

#[derive(Default)]
pub struct Store {
    connection: Option<Connection>,
}

struct Connection {
    runtime: Runtime,
    client: Client,
}

/// The connection string for the stack's Postgres, which Compose publishes on
/// the loopback address.
pub fn dsn(host: &str, port: u16, user: &str, password: &str, database: &str) -> String {
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let port = if port == 0 { 5432 } else { port };
    format!(
        "postgres://{user}:{password}@{host}:{port}/{database}?sslmode=disable&connect_timeout=3"
    )
}

/// Connects and makes sure the table exists.
pub fn open(ctx: &Context, dsn: &str) -> Result<Store> {
    let config: tokio_postgres::Config = dsn
        .parse()
        .map_err(|err| failure(&err).wrap("parse inventory dsn"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Error::new(err.to_string()).wrap("connect inventory"))?;
    let connect = async {
        let (client, connection) = config.connect(NoTls).await?;
        // The error of a lost connection also reaches the next query.
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client.simple_query("").await?;
        Ok(client)
    };
    let client = wait(&runtime, &ctx.with_timeout(PING_TIMEOUT), connect)
        .map_err(|err| err.wrap("ping inventory"))?;
    let connection = Connection { runtime, client };
    connection
        .wait(ctx, connection.client.execute(SCHEMA, &[]))
        .map_err(|err| err.wrap("ensure inventory schema"))?;
    Ok(Store {
        connection: Some(connection),
    })
}

fn failure(err: &tokio_postgres::Error) -> Error {
    match std::error::Error::source(err) {
        Some(cause) => Error::new(format!("{err}: {cause}")),
        None => Error::new(err.to_string()),
    }
}

fn wait<T>(
    runtime: &Runtime,
    ctx: &Context,
    work: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>,
) -> Result<T> {
    runtime.block_on(async {
        tokio::select! {
            biased;
            err = ctx.done() => Err(err),
            result = work => result.map_err(|err| failure(&err)),
        }
    })
}

impl Connection {
    fn wait<T>(
        &self,
        ctx: &Context,
        work: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>,
    ) -> Result<T> {
        wait(&self.runtime, ctx, work)
    }
}

impl Store {
    /// Ends the connection. The store does nothing afterwards.
    pub fn close(&mut self) {
        self.connection = None;
    }

    /// Adds the hosts to the zone, or refreshes when they were last seen.
    pub fn record<S: AsRef<str>>(
        &self,
        ctx: &Context,
        zone: &str,
        source: &str,
        hosts: &[S],
    ) -> Result<()> {
        let Some(connection) = self.connection.as_ref().filter(|_| !zone.is_empty()) else {
            return Ok(());
        };
        let source = if source.is_empty() { "passive" } else { source };
        for host in hosts.iter().map(AsRef::as_ref).filter(|h| !h.is_empty()) {
            connection
                .wait(
                    ctx,
                    connection.client.execute(UPSERT, &[&zone, &host, &source]),
                )
                .map_err(|err| err.wrap(format!("record asset {}", quote(host))))?;
        }
        Ok(())
    }

    /// The hosts remembered for the zone, last seen first.
    pub fn lookup(&self, ctx: &Context, zone: &str) -> Result<Vec<String>> {
        let Some(connection) = self.connection.as_ref().filter(|_| !zone.is_empty()) else {
            return Ok(Vec::new());
        };
        let rows = connection
            .wait(ctx, connection.client.query(LOOKUP, &[&zone]))
            .map_err(|err| err.wrap(format!("lookup zone {}", quote(zone))))?;
        rows.iter()
            .map(|row| row.try_get(0).map_err(|err| failure(&err)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn dsn_defaults_to_the_published_port() {
        assert_eq!(
            dsn("", 0, "decepticon", "pw", "litellm"),
            "postgres://decepticon:pw@127.0.0.1:5432/litellm?sslmode=disable&connect_timeout=3"
        );
        assert_eq!(
            dsn("db.example", 6543, "u", "p", "d"),
            "postgres://u:p@db.example:6543/d?sslmode=disable&connect_timeout=3"
        );
    }

    #[test]
    fn default_store_does_nothing() {
        let ctx = Context::background();
        let mut store = Store::default();
        store.close();
        store.record(&ctx, "z", "passive", &["a"]).unwrap();
        assert!(store.lookup(&ctx, "z").unwrap().is_empty());
    }

    #[test]
    fn open_fails_without_a_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = open(&Context::background(), &dsn("", port, "u", "p", "d")).err();
        let text = err.unwrap().to_string();
        assert!(text.starts_with("ping inventory: "), "{text}");
    }

    /// Runs against a throwaway Postgres named by `INVENTORY_TEST_DSN`.
    #[test]
    fn live_inventory() {
        let Ok(dsn) = std::env::var("INVENTORY_TEST_DSN") else {
            eprintln!("skipped: set INVENTORY_TEST_DSN to run the live inventory test");
            return;
        };
        let ctx = Context::background();
        let store = open(&ctx, &dsn).unwrap();
        let zone = "itest.example.com";
        let host = |name: &str| format!("{name}.{zone}");
        let first = [host("a"), host("b"), String::new()];
        store.record(&ctx, zone, "passive", &first).unwrap();
        let second = [host("a"), host("c")];
        store.record(&ctx, zone, "passive-dns", &second).unwrap();
        let found: BTreeSet<String> = store.lookup(&ctx, zone).unwrap().into_iter().collect();
        let want = BTreeSet::from([host("a"), host("b"), host("c")]);
        assert_eq!(found, want);
        let other = store.lookup(&ctx, "other.example.com").unwrap();
        assert!(other.is_empty(), "{other:?}");
    }
}
