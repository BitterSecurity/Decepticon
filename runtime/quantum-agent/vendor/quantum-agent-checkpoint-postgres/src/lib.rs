//! Postgres backend for QuantumAgent (`langgraph-checkpoint-postgres`): the checkpointer
//! ([`PgSaver`], shallow mode included) and the long-term store ([`PostgresStore`]), with the
//! shared connection budget ([`budget`]) and verified TLS (feature `tls`).

#![forbid(unsafe_code)]

pub mod budget;
pub(crate) mod group;
pub mod saver;
pub mod store;
#[cfg(feature = "tls")]
pub mod tls;

pub use saver::{PgSaver, Window};
pub use store::PostgresStore;
