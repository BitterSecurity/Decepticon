//! Port of `clients/launcher/internal/engagement`: which engagement a session
//! runs, its enforced scope, and its threads on the LangGraph server.

mod cancel;
mod direct_scope;
mod discovery;
mod goaddr;
mod gojson;
mod gourl;
mod http;
mod lifecycle;
mod scope_preview;
mod scope_read;
mod scope_targets;
mod transcript;
mod workspace;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::internal::platform::go::join;

pub use cancel::{RunHandle, cancel_run, find_active_run};
pub use http::HttpClient;
pub use lifecycle::{is_started, mark_started};
pub use scope_read::ScopeSummary;
pub use transcript::{
    ThreadState, TranscriptMessage, default_logs_client, fetch_thread_state, find_busy_thread,
    replay_limit, resolve_thread_id,
};
pub use workspace::{EngagementEntry, resolve_existing, resolve_existing_at, scan_engagements};

pub const ASSISTANT_SOUNDWAVE: &str = "soundwave";
pub const ASSISTANT_DECEPTICON: &str = "decepticon";
pub const ASSISTANT_BLUE_CELL: &str = "blue_cell";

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
