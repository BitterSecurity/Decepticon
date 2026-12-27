//! Ports of the commands under `clients/launcher/cmd`.

mod attach;
mod cancel;
mod compose_probe;
pub mod desktop_bootstrap;
pub mod desktop_browser;
mod desktop_overlay;
pub mod desktop_runtime;
pub mod desktop_sandbox;
pub mod desktop_settings_policy;
pub mod desktop_terminal;
pub mod doctor;
mod doctor_deep;
mod doctor_share;
mod health;
pub mod infracontrol;
pub mod legacy_credentials;
pub mod local_models;
pub mod logs;
pub mod mcp;
mod migrate;
pub mod ollama_models;
mod onboard;
mod onboard_gate;
pub mod probe_urls;
mod remove;
mod root;
mod runtime_controls;
mod serve;
pub mod skill;
mod start;
mod status;
mod stop;
#[cfg(test)]
mod testing;
mod update;
pub mod workflow;

pub use root::{execute, version};
