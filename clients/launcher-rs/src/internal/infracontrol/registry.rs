use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, SecondsFormat, Utc};

use super::{WorkloadState, WorkloadStatus};

/// One in-memory record of a workload this daemon has touched. Records do not
/// survive a daemon restart.
#[derive(Debug, Clone)]
pub struct RegistryEntry {
    pub state: WorkloadState,
    pub engagement_id: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Default)]
struct Inner {
    entries: BTreeMap<String, RegistryEntry>,
    locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

/// Workload records plus the per-workload mutex that serializes concurrent
/// start and stop. A second `ops_start("ad")` waits for the first, sees the
/// recorded state and does not run compose again.
#[derive(Default)]
pub struct Registry {
    inner: Mutex<Inner>,
}

impl Registry {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The per-workload mutex, created on first reference.
    pub fn lock_for(&self, workload: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.inner().locks.entry(workload.to_owned()).or_default())
    }

    /// Records a state. An empty engagement keeps the recorded one.
    pub fn set(&self, workload: &str, state: WorkloadState, engagement_id: &str) {
        let mut inner = self.inner();
        let entry = inner
            .entries
            .entry(workload.to_owned())
            .or_insert_with(|| RegistryEntry {
                state,
                engagement_id: String::new(),
                updated_at: Utc::now(),
            });
        entry.state = state;
        if !engagement_id.is_empty() {
            engagement_id.clone_into(&mut entry.engagement_id);
        }
        entry.updated_at = Utc::now();
    }

    pub fn get(&self, workload: &str) -> Option<RegistryEntry> {
        self.inner().entries.get(workload).cloned()
    }

    pub fn snapshot(&self) -> Vec<WorkloadStatus> {
        self.inner()
            .entries
            .iter()
            .map(|(workload, entry)| WorkloadStatus {
                workload: workload.clone(),
                state: entry.state,
                engagement_id: entry.engagement_id.clone(),
                since: entry.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            })
            .collect()
    }

    /// Every workload of `engagement_id` that is not already stopped. The caller
    /// takes the per-workload mutexes before it stops each one.
    pub fn workloads_for_engagement(&self, engagement_id: &str) -> Vec<String> {
        self.inner()
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.engagement_id == engagement_id && entry.state != WorkloadState::Stopped
            })
            .map(|(workload, _)| workload.clone())
            .collect()
    }
}
