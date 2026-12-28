//! How an approval request reaches an operator, and how the answer comes back.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::time::sleep;

use super::policy::{ApprovalPolicyRule, text};
use crate::python_tool::truthy;
use crate::research::traces::python_ensure_ascii;

const FILE_POLL: Duration = Duration::from_millis(250);
const MEMORY_POLL: Duration = Duration::from_millis(50);

/// A tool call that waits for an operator, or that is only recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub request_id: String,
    pub engagement_name: String,
    pub agent_name: String,
    pub tool_name: String,
    pub tool_args_redacted: Value,
    pub matched_rule: ApprovalPolicyRule,
    pub reason: String,
    pub created_at: f64,
}

impl ApprovalRequest {
    pub fn to_json(&self) -> Value {
        // A distinct kind, so operator UIs do not show an audit as pending.
        let kind = if self.matched_rule.audit_only {
            "approval_audit"
        } else {
            "approval_request"
        };
        json!({
            "kind": kind,
            "request_id": self.request_id,
            "engagement_name": self.engagement_name,
            "agent_name": self.agent_name,
            "tool_name": self.tool_name,
            "tool_args_redacted": self.tool_args_redacted,
            "matched_rule": self.matched_rule.wire(),
            "reason": self.reason,
            "created_at": self.created_at,
            "metadata": {},
        })
    }
}

/// The operator's answer: `allow`, `redirect` with other arguments, or
/// anything else to deny.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalDecision {
    pub request_id: String,
    pub action: String,
    pub operator_note: String,
    pub redirect_args: Option<Value>,
}

/// Carries requests to an operator and decisions back. Implement it to connect
/// another operator interface.
pub trait ApprovalTransport: Send + Sync {
    fn submit(&self, request: &ApprovalRequest) -> io::Result<()>;

    /// Waits for the decision on `request_id`, or gives `None` after `timeout`.
    fn wait_for_decision<'a>(
        &'a self,
        request_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Option<ApprovalDecision>>;
}

/// Keeps requests and decisions in memory, for an operator in this process.
#[derive(Debug, Default)]
pub struct InProcessApprovalTransport {
    queue: Mutex<Queue>,
}

#[derive(Debug, Default)]
struct Queue {
    submitted: Vec<ApprovalRequest>,
    decisions: HashMap<String, ApprovalDecision>,
}

impl InProcessApprovalTransport {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn provide_decision(&self, decision: ApprovalDecision) {
        let id = decision.request_id.clone();
        self.queue().decisions.insert(id, decision);
    }

    /// The submitted requests, without the calls that are only recorded. As in
    /// Python, a request stays here after its decision.
    pub fn pending(&self) -> Vec<ApprovalRequest> {
        let queue = self.queue();
        let waiting = queue.submitted.iter();
        waiting
            .filter(|request| !request.matched_rule.audit_only)
            .cloned()
            .collect()
    }
}

impl ApprovalTransport for InProcessApprovalTransport {
    fn submit(&self, request: &ApprovalRequest) -> io::Result<()> {
        self.queue().submitted.push(request.clone());
        Ok(())
    }

    fn wait_for_decision<'a>(
        &'a self,
        request_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Option<ApprovalDecision>> {
        Box::pin(poll(MEMORY_POLL, timeout, || {
            self.queue().decisions.remove(request_id)
        }))
    }
}

/// Appends requests to one JSONL file and reads decisions from another. The web
/// bridge uses the same two files.
#[derive(Clone, Debug)]
pub struct FileBackedApprovalTransport {
    pub requests: PathBuf,
    pub decisions: PathBuf,
}

impl FileBackedApprovalTransport {
    pub fn for_workspace(workspace: &Path) -> Self {
        let approvals = workspace.join("approvals");
        Self {
            requests: approvals.join("requests.jsonl"),
            decisions: approvals.join("decisions.jsonl"),
        }
    }

    fn find_decision(&self, request_id: &str) -> Option<ApprovalDecision> {
        let data = fs::read_to_string(&self.decisions).ok()?;
        data.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|record| {
                record.get("kind").and_then(Value::as_str) == Some("approval_decision")
                    && record.get("request_id").and_then(Value::as_str) == Some(request_id)
            })
            .map(|record| {
                let given = |key: &str| record.get(key).filter(|value| truthy(value)).map(text);
                ApprovalDecision {
                    request_id: request_id.into(),
                    action: given("action").unwrap_or_else(|| "deny".into()),
                    operator_note: given("operator_note").unwrap_or_default(),
                    redirect_args: record
                        .get("redirect_args")
                        .filter(|args| !args.is_null())
                        .cloned(),
                }
            })
    }
}

impl ApprovalTransport for FileBackedApprovalTransport {
    fn submit(&self, request: &ApprovalRequest) -> io::Result<()> {
        for path in [&self.requests, &self.decisions] {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.requests)?;
        writeln!(
            file,
            "{}",
            python_ensure_ascii(&request.to_json().to_string())
        )
    }

    fn wait_for_decision<'a>(
        &'a self,
        request_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Option<ApprovalDecision>> {
        Box::pin(poll(FILE_POLL, timeout, || self.find_decision(request_id)))
    }
}

/// Asks for a decision every `interval`. It asks at least once.
async fn poll(
    interval: Duration,
    timeout: Duration,
    decision: impl Fn() -> Option<ApprovalDecision>,
) -> Option<ApprovalDecision> {
    let started = Instant::now();
    loop {
        if let Some(decision) = decision() {
            return Some(decision);
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return None;
        }
        sleep(interval.min(remaining)).await;
    }
}
