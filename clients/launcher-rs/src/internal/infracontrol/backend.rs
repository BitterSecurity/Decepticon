use serde::{Deserialize, Serialize};

use super::{Context, Error};

/// The narrow vocabulary the API uses for a workload's lifecycle. The agent
/// never sees states specific to a container runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadState {
    Running,
    Starting,
    Stopping,
    Stopped,
    Unknown,
}

impl WorkloadState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Unknown => "unknown",
        }
    }
}

/// What [`Backend::start`] returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handle {
    pub workload: String,
    pub state: WorkloadState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engagement_id: String,
}

/// One row of the `/v1/profiles` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkloadStatus {
    pub workload: String,
    pub state: WorkloadState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engagement_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub since: String,
}

/// The substrate that starts and stops workloads (ADR-0006 §5'). Calls block;
/// the server runs them off its request threads.
pub trait Backend: Send + Sync {
    /// Brings up the workload.
    fn start(&self, ctx: &Context, workload: &str, engagement_id: &str) -> Result<Handle, Error>;

    /// Tears down the workload.
    fn stop(&self, ctx: &Context, workload: &str) -> Result<(), Error>;

    /// Workload states known to the substrate. Empty means "use the registry".
    fn list(&self, ctx: &Context) -> Result<Vec<WorkloadStatus>, Error>;

    /// Identifies the backend in `/v1/health`.
    fn name(&self) -> &str;
}
