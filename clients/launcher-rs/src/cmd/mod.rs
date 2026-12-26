//! Ports of the commands under `clients/launcher/cmd`.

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
pub mod infracontrol;
pub mod legacy_credentials;
pub mod local_models;
pub mod logs;
pub mod mcp;
pub mod ollama_models;
pub mod probe_urls;
mod root;
pub mod skill;
#[cfg(test)]
mod testing;
pub mod workflow;

pub use root::{execute, version};
