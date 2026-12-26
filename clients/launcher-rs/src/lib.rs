//! The host launcher: a Rust port of `clients/launcher`, one module per Go package.

mod cmd;
mod cobra;
mod internal;

pub use cmd::execute;
