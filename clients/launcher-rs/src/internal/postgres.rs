//! A connection to the stack's Postgres for code that is not async.

use tokio::runtime::Runtime;
use tokio_postgres::{Client, Config, NoTls};

use super::platform::go::{Context, Error, Result};

pub struct Connection {
    runtime: Runtime,
    pub client: Client,
}

impl Connection {
    /// Connects and waits for a first answer.
    pub fn open(ctx: &Context, config: &Config) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| Error::new(err.to_string()))?;
        let connect = async {
            let (client, connection) = config.connect(NoTls).await?;
            // The error of a lost connection also reaches the next query.
            tokio::spawn(async move {
                let _ = connection.await;
            });
            client.simple_query("").await?;
            Ok(client)
        };
        let client = wait(&runtime, ctx, connect)?;
        Ok(Self { runtime, client })
    }

    pub fn wait<T>(
        &self,
        ctx: &Context,
        work: impl Future<Output = std::result::Result<T, tokio_postgres::Error>>,
    ) -> Result<T> {
        wait(&self.runtime, ctx, work)
    }
}

pub fn failure(err: &tokio_postgres::Error) -> Error {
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
