//! Background commands, at most one for each session.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde::Serialize;

/// The wire form of a job. `generation` ties it to one submitted command and
/// stays inside the daemon.
#[derive(Clone, Debug, Serialize)]
pub(super) struct BackgroundJob {
    pub(super) session: String,
    pub(super) key: String,
    pub(super) command: String,
    pub(super) initial_markers: usize,
    pub(super) started_at: f64,
    pub(super) workspace_path: String,
    pub(super) status: &'static str,
    pub(super) exit_code: Option<i32>,
    pub(super) completed_at: Option<f64>,
    pub(super) consumed: bool,
    #[serde(skip)]
    pub(super) generation: Option<String>,
}

impl BackgroundJob {
    pub(super) fn running(&self) -> bool {
        self.status == "running"
    }
}

/// Seconds since the machine started, like Python `time.monotonic()`; wall-clock
/// changes do not move it.
pub(super) fn monotonic() -> f64 {
    static START: LazyLock<(f64, Instant)> = LazyLock::new(|| {
        let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
        let uptime = uptime.split(' ').next().and_then(|text| text.parse().ok());
        (uptime.unwrap_or(0.0), Instant::now())
    });
    START.0 + START.1.elapsed().as_secs_f64()
}

#[derive(Default)]
pub(super) struct Jobs(Mutex<HashMap<String, BackgroundJob>>);

impl Jobs {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, BackgroundJob>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn register(&self, job: BackgroundJob) {
        self.lock().insert(job.key.clone(), job);
    }

    pub(super) fn get(&self, key: &str) -> Option<BackgroundJob> {
        self.lock().get(key).cloned()
    }

    /// Records the exit code of the job that ran as `generation`, unless a newer
    /// command has replaced it or it is already done.
    pub(super) fn mark_complete(&self, key: &str, generation: Option<&str>, exit_code: i32) {
        if let Some(job) = self.lock().get_mut(key)
            && job.running()
            && job.generation.as_deref() == generation
        {
            job.status = "done";
            job.exit_code = Some(exit_code);
            job.completed_at = Some(monotonic());
        }
    }

    pub(super) fn remove(&self, key: &str) {
        self.lock().remove(key);
    }
}
