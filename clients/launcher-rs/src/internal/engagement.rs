//! Port of `clients/launcher/internal/engagement`: which engagement a session
//! runs, its enforced scope, and its threads on the LangGraph server.

mod auth;
mod cancel;
mod direct_scope;
mod discovery;
mod lifecycle;
mod picker;
mod scope_preview;
mod scope_read;
mod scope_targets;
mod select;
mod transcript;
mod wizard;
mod workspace;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::internal::platform::go::join;

pub use auth::API_TOKEN_ENV;
pub use cancel::{cancel_run, find_active_run};
pub use lifecycle::mark_started;
pub use scope_read::ScopeSummary;
pub use select::select;
pub use transcript::{
    default_logs_client, fetch_thread_state, find_busy_thread, replay_limit, resolve_thread_id,
};
pub use workspace::{EngagementEntry, resolve_existing_at, scan_engagements};
pub const ASSISTANT_DECEPTICON: &str = "decepticon";
/// What the launcher starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    pub assistant_id: String,
    pub engagement: String,
    pub workspace_path: PathBuf,
    pub mode: String,
    pub target: String,
    /// The engagement has an enforced machine scope with a target.
    pub authorization_confirmed: bool,
}

fn engagement_dir(home: &Path, slug: &str) -> PathBuf {
    join(&[home, Path::new("workspace"), Path::new(slug)])
}
