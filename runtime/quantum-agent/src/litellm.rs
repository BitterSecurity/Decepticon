//! What runs before the LiteLLM proxy: it drops root, writes the runtime
//! configuration and checks Anthropic and Ollama, then starts the proxy.
//!
//! Port of `config/litellm_compose_start.py`, `litellm_dynamic_config.py`,
//! `ollama_probe.py` and the first half of `litellm_startup.py`. The provider
//! handlers and the proxy itself stay a Python program.

mod config;
mod egress;
mod ollama;
mod prepare;
mod requested;
mod routes;
mod start;
mod tables;

use std::collections::BTreeMap;

pub use start::{Paths, Stop, start};

/// The environment variables of the process.
type Env = BTreeMap<String, String>;

/// Python `os.environ.get(name, "")`.
fn variable<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map_or("", String::as_str)
}

#[cfg(test)]
mod tests;
