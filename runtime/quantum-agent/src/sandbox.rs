//! Local-only sandbox boundary: approved RoE and admitted OpenShell sessions.

pub mod admission;
pub mod backend;
pub mod client;
pub mod daemon;
pub mod gateway;
pub mod local;
pub mod policy;
pub mod provision;
pub mod public_web;
pub mod public_web_policy;
mod reconcile;
pub mod roe;
pub(crate) mod shell;
pub mod transport;
pub(crate) mod work_graph;
pub mod work_reconciliation;
pub mod work_runtime;
