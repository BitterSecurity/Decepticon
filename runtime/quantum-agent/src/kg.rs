//! The typed engagement graph and the one scoped client that stores it.
//!
//! [`graph`] ports `decepticon_core/types/kg.py`. [`store`], [`observations`],
//! [`snapshot`] and [`migrations`] port `middleware/kg_internal`. [`driver`] is
//! the only place that talks to Neo4j for them.

pub mod driver;
pub mod graph;
pub mod kinds;
pub mod migrations;
pub mod observations;
pub mod snapshot;
pub mod store;

#[cfg(test)]
mod tests;
