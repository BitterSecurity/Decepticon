//! The parts of the checkpoint, each with its own time limit.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Instant;

use quantum_agent_harness::prelude::Fail;
use serde_json::Value;

use super::files::{
    CheckpointEvent, append_event, write_findings, write_opplan, write_partial_executive,
};
use super::{PER_COMPONENT_FLUSH, StateProvider};
use crate::python_file::python_path;
use crate::python_tool::truthy;
use crate::python_value::{python_repr_str, text};

/// What the checkpoint wrote.
#[derive(Clone, Debug, Default)]
pub(super) struct FlushResult {
    pub(super) workspace: Option<PathBuf>,
    pub(super) findings_written: usize,
    pub(super) opplan_written: bool,
    pub(super) executive_written: bool,
    pub(super) event_written: bool,
    pub(super) errors: Vec<String>,
}

/// Python `repr(error)`.
pub(super) fn error_repr(error: &Fail) -> String {
    match error {
        Fail::Py(kind, message) => format!("{kind}({})", python_repr_str(message)),
        other => format!("{other:?}"),
    }
}

impl FlushResult {
    pub(super) fn failed(error: String) -> Self {
        Self {
            errors: vec![error],
            ..Self::default()
        }
    }

    pub(super) fn summary_line(&self, signal_name: &str) -> String {
        let Some(workspace) = &self.workspace else {
            return format!("[shutdown] {signal_name}: no workspace; skipped checkpoint");
        };
        let done = |written: bool| if written { "ok" } else { "skip" };
        let mut parts = vec![
            format!("findings={}", self.findings_written),
            format!("opplan={}", done(self.opplan_written)),
            format!("executive={}", done(self.executive_written)),
        ];
        if self.event_written {
            parts.push("event=ok".into());
        }
        if !self.errors.is_empty() {
            parts.push(format!("errors={}", self.errors.len()));
        }
        let parts = parts.join(" ");
        format!(
            "[shutdown] {signal_name}: {parts} -> {}",
            workspace.display()
        )
    }

    /// Runs one part on a thread, because a file operation cannot be stopped,
    /// and goes on without it when its time is over.
    pub(super) fn step<T: Send + 'static>(
        &mut self,
        label: &str,
        deadline: Instant,
        part: impl FnOnce() -> Result<T, Fail> + Send + 'static,
    ) -> Option<T> {
        let left = deadline.saturating_duration_since(Instant::now());
        let limit = left.min(PER_COMPONENT_FLUSH);
        if limit.is_zero() {
            return None;
        }
        let (sender, receiver) = channel();
        let worker = thread::Builder::new()
            .name(format!("decepticon-shutdown-{label}"))
            // The receiver is gone once the limit has passed.
            .spawn(move || sender.send(part()).ok());
        let error = match worker.map(|_| receiver.recv_timeout(limit)) {
            Ok(Ok(Ok(value))) => return Some(value),
            Ok(Ok(Err(error))) => error_repr(&error),
            Ok(Err(RecvTimeoutError::Timeout)) => {
                format!("timed out after {:.2}s", limit.as_secs_f64())
            }
            Ok(Err(RecvTimeoutError::Disconnected)) => "panic".into(),
            Err(error) => error.to_string(),
        };
        self.errors.push(format!("{label}: {error}"));
        None
    }
}

fn resolve_workspace(state: &Value) -> Option<PathBuf> {
    let raw = state.get("workspace_path").filter(|path| truthy(path))?;
    let path = python_path(&text(raw));
    if !path.exists() {
        std::fs::create_dir_all(&path).ok()?;
    }
    Some(path)
}

pub(super) fn run_flush(
    provider: Option<&StateProvider>,
    signal_name: &str,
    deadline: Instant,
) -> FlushResult {
    let state = match provider.map(|provider| provider()) {
        None => return FlushResult::default(),
        Some(Ok(state)) => Arc::new(state),
        Some(Err(error)) => {
            let error = format!("state_provider failed: {}", error_repr(&error));
            return FlushResult::failed(error);
        }
    };
    let Some(workspace) = resolve_workspace(&state) else {
        return FlushResult::default();
    };
    let mut result = FlushResult {
        workspace: Some(workspace.clone()),
        ..FlushResult::default()
    };
    let given = || (state.clone(), workspace.clone());

    let (view, root) = given();
    result.findings_written = result
        .step("findings", deadline, move || write_findings(&view, &root))
        .unwrap_or_default();
    let (view, root) = given();
    result.opplan_written = result
        .step("opplan", deadline, move || write_opplan(&view, &root))
        .unwrap_or_default();
    let (view, root) = given();
    result.executive_written = result
        .step("executive", deadline, move || {
            write_partial_executive(&view, &root)
        })
        .unwrap_or_default();
    let event = CheckpointEvent {
        signal: signal_name.to_owned(),
        findings_written: result.findings_written,
        executive_written: result.executive_written,
        opplan_written: result.opplan_written,
    };
    result.event_written = result
        .step("event", deadline, move || append_event(&workspace, &event))
        .unwrap_or_default();
    result
}
