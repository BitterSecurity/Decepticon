//! Port of `clients/launcher/internal/infracontrol`: the ADR-0006 agent-driven
//! container lifecycle daemon and its backend.
//!
//! The daemon is the only process that holds the docker socket. The agent calls
//! it over a Unix domain socket bind-mounted into langgraph, and only langgraph.

mod allowlist;
mod backend;
mod bhce_admin;
mod bhce_digest;
mod cgroup;
mod client;
mod compose_env;
mod docker_compose_backend;
mod error;
pub(crate) mod gofs;
pub(crate) mod gostd;
mod labels;
mod launchd;
mod logger;
mod memory;
mod paths;
mod registry;
mod server;
mod server_listen;
mod service;
mod systemd;
mod uds;
mod workspace;

pub use allowlist::{ALLOWLIST_EXTRA_ENV, Allowlist, DEFAULT_ALLOWLIST, load_allowlist};
pub use backend::{Backend, Handle, WorkloadState, WorkloadStatus};
pub use client::daemon_get;
pub use compose_env::{
    COMPOSE_PROJECT_ENV, compose_command_env, compose_project_name, litellm_runtime_user_for,
};
pub use docker_compose_backend::{DockerComposeBackend, user_compose_override_file};
pub(crate) use gostd::json_html_escape;
pub use launchd::LaunchdManager;
pub use logger::Logger;
pub use paths::{
    CONTAINER_SOCKET_PATH, ensure_run_dir, host_socket_path, pid_file_path, run_dir_override,
    service_unit_name, stack_name,
};
pub use server::Server;
pub use service::{InstallSpec, ServiceManager, detect_service_manager, managed_run_dir_matches};
pub use systemd::SystemdManager;
pub use uds::{connect_unix, is_socket};
pub use workspace::record_engagement_workspace;

use crate::internal::platform::go::{Context, Error};

#[cfg(test)]
mod tests;
