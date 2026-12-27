//! Optional approval gate for high-impact tool calls.
//!
//! A call that matches the policy is sent to an operator and waits for an
//! answer. Without one, the rule decides, by default to deny. An operator's
//! approval does not replace the scope checks that come after this gate.

mod policy;
mod redaction;
mod transport;

use std::path::Path;
use std::sync::Arc;

use quantum_agent_harness::agents::Middleware;
use quantum_agent_harness::prelude::messages;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde_json::{Value, json};

use crate::python_tool::now_seconds;
use policy::CompiledPolicy;
use redaction::redact;

pub use policy::{ApprovalPolicyRule, default_high_impact_policy};
pub use transport::{
    ApprovalDecision, ApprovalRequest, ApprovalTransport, FileBackedApprovalTransport,
    InProcessApprovalTransport,
};

pub fn enabled_from_env() -> bool {
    let value = std::env::var("DECEPTICON_HITL__ENABLED").unwrap_or_default();
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub struct HitlApprovalMiddleware {
    gate: Arc<Gate>,
}

struct Gate {
    agent_name: String,
    engagement_name: String,
    policy: CompiledPolicy,
    /// Without one, each call uses the files in its own workspace, because one
    /// server runs many engagements.
    transport: Option<Arc<dyn ApprovalTransport>>,
}

/// What to do with a call once the gate has judged it.
enum Verdict {
    Run,
    RunWith(Value),
    Deny(String),
}

impl HitlApprovalMiddleware {
    /// The default policy over the approval files of each call's workspace.
    pub fn new(agent_name: String) -> Self {
        let engagement_name = std::env::var("DECEPTICON_ENGAGEMENT_ID")
            .unwrap_or_else(|_| "default-engagement".into());
        Self::with_policy(
            default_high_impact_policy(),
            None,
            engagement_name,
            agent_name,
        )
        .expect("the default policy has valid patterns")
    }

    /// A custom policy, optionally over another transport. It fails on a tool
    /// pattern that cannot be compiled.
    pub fn with_policy(
        policy: Vec<ApprovalPolicyRule>,
        transport: Option<Arc<dyn ApprovalTransport>>,
        engagement_name: String,
        agent_name: String,
    ) -> Result<Self, String> {
        Ok(Self {
            gate: Arc::new(Gate {
                agent_name,
                engagement_name,
                policy: CompiledPolicy::new(policy)?,
                transport,
            }),
        })
    }
}

fn text_field<'a>(state: &'a Value, key: &str) -> Option<&'a str> {
    let text = state.get(key).and_then(Value::as_str);
    text.filter(|text| !text.is_empty())
}

impl Gate {
    fn transport(&self, state: &Value) -> Arc<dyn ApprovalTransport> {
        if let Some(transport) = &self.transport {
            return transport.clone();
        }
        let workspace = text_field(state, "workspace_path")
            .map(str::to_owned)
            .or_else(|| std::env::var("DECEPTICON_WORKSPACE_PATH").ok())
            .unwrap_or_else(|| "/workspace".into());
        Arc::new(FileBackedApprovalTransport::for_workspace(Path::new(
            &workspace,
        )))
    }

    fn engagement(&self, state: &Value) -> String {
        text_field(state, "engagement_name")
            .or(Some(self.engagement_name.as_str()).filter(|name| !name.is_empty()))
            .map(str::to_owned)
            .or_else(|| std::env::var("DECEPTICON_ENGAGEMENT_ID").ok())
            .unwrap_or_default()
    }

    async fn judge(&self, tool: &str, args: &Value, state: &Value) -> Verdict {
        let Some(rule) = self.policy.find(tool, state) else {
            return Verdict::Run;
        };
        let reason = if rule.reason.is_empty() {
            "policy match"
        } else {
            &rule.reason
        };
        let request = ApprovalRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            engagement_name: self.engagement(state),
            agent_name: self.agent_name.clone(),
            tool_name: tool.into(),
            tool_args_redacted: redact(args),
            matched_rule: rule.clone(),
            reason: reason.into(),
            created_at: now_seconds(),
        };
        let transport = self.transport(state);
        // Python raises here; the call does not run in either case.
        if let Err(error) = transport.submit(&request) {
            return Verdict::Deny(format!("approval request could not be submitted: {error}"));
        }
        if rule.audit_only {
            return Verdict::Run;
        }
        let decision = transport
            .wait_for_decision(&request.request_id, rule.timeout())
            .await;
        verdict(rule, decision)
    }
}

fn verdict(rule: &ApprovalPolicyRule, decision: Option<ApprovalDecision>) -> Verdict {
    let decision = decision.unwrap_or_else(|| ApprovalDecision {
        request_id: String::new(),
        action: rule.default_on_timeout.clone(),
        operator_note: format!(
            "no operator response within {:.0}s; defaulting to ``{}``",
            rule.seconds(),
            rule.default_on_timeout
        ),
        redirect_args: None,
    });
    match (decision.action.as_str(), decision.redirect_args) {
        ("allow", _) => Verdict::Run,
        ("redirect", Some(args)) => Verdict::RunWith(args),
        _ => Verdict::Deny(decision.operator_note),
    }
}

fn denial_text(tool: &str, note: &str) -> String {
    let separator = if note.is_empty() { "" } else { ": " };
    format!("HITL gate denied tool call ``{tool}``{separator}{note}")
}

fn denial(request: &ToolCallRequest, tool: &str, note: &str) -> ToolOutput {
    let text = denial_text(tool, note);
    let mut message = messages::tool(text, request.tool_call.id_str(), Some(tool));
    message["status"] = json!("error");
    ToolOutput::Message(message)
}

impl Middleware for HitlApprovalMiddleware {
    fn name(&self) -> String {
        "HITLApprovalMiddleware".into()
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        let gate = self.gate.clone();
        Some(Arc::new(
            move |request: ToolCallRequest, execute: ToolExecute| {
                let gate = gate.clone();
                Box::pin(async move {
                    let registered = request.tool.as_ref().map(|tool| tool.name());
                    let called = request.tool_call.name.as_str();
                    let tool = registered.unwrap_or(called).to_owned();
                    let args = &request.tool_call.args;
                    match gate.judge(&tool, args, &request.state).await {
                        Verdict::Run => execute(request).await,
                        Verdict::RunWith(args) => {
                            let mut call = request.tool_call.clone();
                            call.args = args;
                            execute(request.with_overrides(Some(call), None)).await
                        }
                        Verdict::Deny(note) => Ok(denial(&request, &tool, &note)),
                    }
                })
            },
        ))
    }
}

#[cfg(test)]
mod tests;
