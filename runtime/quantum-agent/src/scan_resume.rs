//! Saves the progress of an engagement in `.resume/checkpoint.json`, so that an
//! interrupted scan can be found again. As in Python, no agent installs this.

use std::path::{Path, PathBuf};

use chrono::Utc;
use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use crate::python_file::{caught, os_fail, read_text};
use crate::python_json::{loads, pretty_ascii};
use crate::python_tool::now_seconds;
use crate::python_value::or_null;

const CHECKPOINT: &str = ".resume/checkpoint.json";

/// The workspace of this process, `/workspace` by default.
pub(crate) fn process_workspace() -> PathBuf {
    std::env::var_os("DECEPTICON_WORKSPACE_PATH")
        .map_or_else(|| PathBuf::from("/workspace"), PathBuf::from)
}

#[derive(Clone, Debug)]
pub struct ScanResumeManager {
    checkpoint: PathBuf,
}

impl ScanResumeManager {
    pub fn from_environment() -> Self {
        Self::for_workspace(&process_workspace())
    }

    pub fn for_workspace(workspace: &Path) -> Self {
        Self {
            checkpoint: workspace.join(CHECKPOINT),
        }
    }

    /// Replaces the checkpoint with the parts of `state` that a resume needs.
    pub fn save_checkpoint(&self, state: &Map<String, Value>) -> Result<PathBuf, Fail> {
        let field = |name: &str, default: Value| state.get(name).cloned().unwrap_or(default);
        let checkpoint = json!({
            "timestamp": now_seconds(),
            "timestamp_iso": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "agent_states": field("agent_states", json!({})),
            "objectives_progress": field("objectives_progress", json!({})),
            "current_wave": or_null(state.get("current_wave")),
            "findings_count": field("findings_count", json!(0)),
            "coverage_count": field("coverage_count", json!(0)),
            "budget_used": field("budget_used", json!(0.0)),
            "exit_reason": or_null(state.get("exit_reason")),
        });
        if let Some(directory) = self.checkpoint.parent() {
            std::fs::create_dir_all(directory).map_err(|error| os_fail(&error, directory))?;
        }
        let staged = self.checkpoint.with_extension("tmp");
        std::fs::write(&staged, pretty_ascii(&checkpoint))
            .map_err(|error| os_fail(&error, &staged))?;
        std::fs::rename(&staged, &self.checkpoint).map_err(|error| os_fail(&error, &staged))?;
        Ok(self.checkpoint.clone())
    }

    /// The saved checkpoint, or `None` without one that can be read.
    pub fn load_checkpoint(&self) -> Result<Option<Value>, Fail> {
        if !self.has_checkpoint() {
            return Ok(None);
        }
        match read_text(&self.checkpoint).and_then(|text| Ok(loads(&text)?)) {
            Ok(checkpoint) => Ok(Some(checkpoint)),
            Err(error) => caught(error, &["JSONDecodeError"]).map(|_| None),
        }
    }

    pub fn has_checkpoint(&self) -> bool {
        self.checkpoint.exists()
    }

    pub fn clear_checkpoint(&self) -> Result<(), Fail> {
        if self.has_checkpoint() {
            std::fs::remove_file(&self.checkpoint)
                .map_err(|error| os_fail(&error, &self.checkpoint))?;
        }
        Ok(())
    }
}

/// The runs below `runs`, `/workspace` by default, that have a checkpoint.
/// Checkpoints that cannot be read are left out.
pub fn list_resumable_runs(runs: Option<&Path>) -> Result<Vec<Value>, Fail> {
    let runs = runs.unwrap_or(Path::new("/workspace"));
    if !runs.exists() {
        return Ok(Vec::new());
    }
    let failed = |error| os_fail(&error, runs);
    let entries = std::fs::read_dir(runs).map_err(failed)?;
    let entries: Result<Vec<_>, _> = entries.map(|entry| Ok(entry?.path())).collect();
    let mut entries = entries.map_err(failed)?;
    entries.sort_unstable();
    Ok(entries.iter().filter_map(|run| resumable(run)).collect())
}

fn resumable(run: &Path) -> Option<Value> {
    let checkpoint = loads(&read_text(&run.join(CHECKPOINT)).ok()?).ok()?;
    let checkpoint = checkpoint.as_object()?;
    Some(json!({
        "run_name": run.file_name()?.to_string_lossy(),
        "path": run.to_string_lossy(),
        "checkpoint_time": or_null(checkpoint.get("timestamp_iso")),
        "findings": checkpoint.get("findings_count").cloned().unwrap_or(json!(0)),
        "exit_reason": or_null(checkpoint.get("exit_reason")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_call::recorded::{files_after, mask, write_files};
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../fixtures/parity-units/internals_middleware.json");

    #[test]
    fn checkpoints_match_recorded_python_files() {
        each_unit(UNITS, "save_checkpoint", |args, expected| {
            let root = tempfile::tempdir().unwrap();
            let scan = ScanResumeManager::for_workspace(root.path());
            assert!(!scan.has_checkpoint());
            let path = scan.save_checkpoint(args[0].as_object().unwrap()).unwrap();
            let workspace = root.path().to_str().unwrap();
            let mut loaded = scan.load_checkpoint().unwrap().unwrap();
            assert!(loaded["timestamp"].take().as_f64().unwrap() > 1e9);
            let actual = json!({
                "path": path.to_string_lossy(),
                "files": files_after(root.path()),
                "loaded": loaded,
            });
            assert_eq!(mask(&actual, workspace), *expected);
            scan.clear_checkpoint().unwrap();
            assert!(!scan.has_checkpoint());
            scan.clear_checkpoint().unwrap();
        });
        each_unit(UNITS, "load_checkpoint", |args, expected| {
            let root = tempfile::tempdir().unwrap();
            write_files(root.path(), &args[0]);
            let loaded = ScanResumeManager::for_workspace(root.path()).load_checkpoint();
            assert_eq!(json!(loaded.unwrap()), *expected, "{}", args[0]);
        });
    }

    #[test]
    fn resumable_runs_match_recorded_python_calls() {
        each_unit(UNITS, "list_resumable_runs", |args, expected| {
            let root = tempfile::tempdir().unwrap();
            write_files(root.path(), &args[0]);
            let runs = root.path().join(args[1].as_str().unwrap());
            let actual = match list_resumable_runs(Some(&runs)) {
                Ok(runs) => json!(runs),
                Err(error) => json!({"raises": error.kind()}),
            };
            let workspace = root.path().to_str().unwrap();
            assert_eq!(mask(&actual, workspace), *expected, "{args:?}");
        });
    }
}
