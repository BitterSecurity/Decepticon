//! Decepticon role graph assembly over Quantum Agent Harness.

pub mod intake;
pub mod prompt;

use std::sync::Arc;

use quantum_agent_harness::agents::{
    AgentOpts, Middleware, MiddlewareRef, create_quantum_agent, system_message,
};
use quantum_agent_harness::prelude::*;

use crate::{
    engagement, event_log, filesystem, hitl, prompt_injection_shield, search, skillogy, slots,
    step_budget, subagent_transcript, time_window, tool_call_ids::ToolCallIdSanitizingMiddleware,
    untrusted_output, workflow,
};

pub struct AgentBuild {
    pub model: Arc<dyn ChatModel>,
    pub role: String,
    pub system_prompt: String,
    pub backend: BackendRef,
    pub subagents: Vec<CompiledSubAgent>,
    pub tools: Vec<ToolRef>,
    pub model_info: ModelInfo,
    pub step_budget: Option<usize>,
    pub budget: Option<MiddlewareRef>,
    pub sandbox_notification: Option<MiddlewareRef>,
    pub model_override: Option<MiddlewareRef>,
    pub run_controls: Option<MiddlewareRef>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum GraphObservationPolicy {
    #[default]
    LegacyWorkspaceFile,
    RuntimeEventsOnly,
}

struct GraphBuildMode {
    observation: GraphObservationPolicy,
    approved_roe_sha256: Option<crate::work_store::Sha256Digest>,
}

pub fn build_agent(options: AgentBuild) -> Result<Graph, Fail> {
    let name = options.role.clone();
    build_agent_named(
        options,
        name,
        true,
        None,
        None,
        None,
        GraphBuildMode {
            observation: GraphObservationPolicy::LegacyWorkspaceFile,
            approved_roe_sha256: None,
        },
    )
}

pub fn build_agent_with_kg(
    options: AgentBuild,
    kg_context: Option<MiddlewareRef>,
) -> Result<Graph, Fail> {
    build_agent_with_kg_observed(
        options,
        kg_context,
        GraphObservationPolicy::LegacyWorkspaceFile,
        None,
    )
}

pub(crate) fn build_agent_with_kg_observed(
    options: AgentBuild,
    kg_context: Option<MiddlewareRef>,
    observation: GraphObservationPolicy,
    approved_roe_sha256: Option<crate::work_store::Sha256Digest>,
) -> Result<Graph, Fail> {
    let name = options.role.clone();
    build_agent_named(
        options,
        name,
        true,
        None,
        kg_context,
        None,
        GraphBuildMode {
            observation,
            approved_roe_sha256,
        },
    )
}

/// Attach the launcher's workload notifications only to the coordinator.
pub fn build_agent_with_ops(
    options: AgentBuild,
    notification: Option<MiddlewareRef>,
) -> Result<Graph, Fail> {
    build_agent_with_ops_observed(
        options,
        notification,
        GraphObservationPolicy::LegacyWorkspaceFile,
        None,
    )
}

pub(crate) fn build_agent_with_ops_observed(
    options: AgentBuild,
    notification: Option<MiddlewareRef>,
    observation: GraphObservationPolicy,
    approved_roe_sha256: Option<crate::work_store::Sha256Digest>,
) -> Result<Graph, Fail> {
    let name = options.role.clone();
    build_agent_named(
        options,
        name,
        true,
        None,
        None,
        notification,
        GraphBuildMode {
            observation,
            approved_roe_sha256,
        },
    )
}

/// Build a specialist for delegation, with its invocation transcript in graph state.
pub fn build_delegated_agent(options: AgentBuild, name: &str) -> Result<Graph, Fail> {
    build_delegated_agent_with_kg(options, name, None)
}

pub fn build_delegated_agent_with_kg(
    options: AgentBuild,
    name: &str,
    kg_context: Option<MiddlewareRef>,
) -> Result<Graph, Fail> {
    build_delegated_agent_with_kg_observed(
        options,
        name,
        kg_context,
        GraphObservationPolicy::LegacyWorkspaceFile,
        None,
    )
}

pub(crate) fn build_delegated_agent_with_kg_observed(
    options: AgentBuild,
    name: &str,
    kg_context: Option<MiddlewareRef>,
    observation: GraphObservationPolicy,
    approved_roe_sha256: Option<crate::work_store::Sha256Digest>,
) -> Result<Graph, Fail> {
    let role = options.role.clone();
    let mut graph = build_agent_named(
        options,
        role,
        true,
        Some(name.to_owned()),
        kg_context,
        None,
        GraphBuildMode {
            observation,
            approved_roe_sha256,
        },
    )?;

    // The parent checkpoint already has prior transcript entries. A child must
    // return only events from this invocation or the parent append reducer
    // would copy the old entries a second time.
    graph
        .input_keys
        .retain(|key| key != subagent_transcript::STATE_KEY);
    Ok(graph)
}

/// Autohunt shares Soundwave's Plan-only slots and model role, but its
/// bootstrap graph has its own name and no interview workflow checkpoint.
pub fn build_autohunt_agent(options: AgentBuild) -> Result<Graph, Fail> {
    if options.role != "soundwave" {
        return Err(Fail::Py(
            "ValueError",
            "Autohunt requires the Soundwave planning role".into(),
        ));
    }
    build_agent_named(
        options,
        "autohunt".into(),
        false,
        None,
        None,
        None,
        GraphBuildMode {
            observation: GraphObservationPolicy::LegacyWorkspaceFile,
            approved_roe_sha256: None,
        },
    )
}

fn build_agent_named(
    options: AgentBuild,
    name: String,
    planning_workflow: bool,
    delegated_name: Option<String>,
    kg_context: Option<MiddlewareRef>,
    opscontrol_notification: Option<MiddlewareRef>,
    mode: GraphBuildMode,
) -> Result<Graph, Fail> {
    let AgentBuild {
        model,
        role,
        system_prompt,
        backend,
        subagents,
        mut tools,
        model_info,
        step_budget,
        budget,
        sandbox_notification,
        model_override,
        run_controls,
    } = options;
    let contract = slots::builtin_slot_contract();
    let role_slots = contract
        .for_role(&role)
        .ok_or_else(|| Fail::Py("ValueError", format!("unknown middleware role: {role}")))?;
    let mut middleware: Vec<MiddlewareRef> = vec![];
    if matches!(role.as_str(), "decepticon" | "vulnresearch") && !subagents.is_empty() {
        middleware.push(Arc::new(subagent_transcript::ParentTranscriptMiddleware));
    }
    if let Some(name) = delegated_name {
        middleware.push(Arc::new(
            subagent_transcript::DelegatedTranscriptMiddleware::new(name),
        ));
    }
    let execution_workflow = !matches!(
        role.as_str(),
        "soundwave"
            | "autohunt"
            | "blue_cell"
            | "autobot"
            | "vulnresearch"
            | "detector"
            | "verifier"
            | "patcher"
            | "scanner"
            | "exploiter"
    );
    if execution_workflow {
        middleware.push(Arc::new(
            workflow::runtime::WorkflowMiddleware::bundled(role.clone())
                .map_err(|error| Fail::Py("ValueError", error))?,
        ));
    } else if role == "soundwave" && planning_workflow {
        middleware.push(Arc::new(
            workflow::runtime::WorkflowMiddleware::bundled_planning()
                .map_err(|error| Fail::Py("ValueError", error))?,
        ));
    }
    if role == "decepticon" {
        tools.push(search::runtime::inspect_artifacts_tool());
        tools.extend(search::runtime::artifact_mutation_tools(backend.clone()));
        middleware.push(Arc::new(search::runtime::SearchCheckpointMiddleware::new(
            backend.clone(),
        )));
    }
    let mut subagents = Some(subagents);
    for slot in role_slots {
        match slot.as_str() {
            "engagement-context" => {
                middleware.push(Arc::new(engagement::EngagementContextMiddleware))
            }
            "time-window" => {
                middleware.push(Arc::new(if let Some(digest) = &mode.approved_roe_sha256 {
                    time_window::TimeWindowMiddleware::requiring_approved_policy(digest.clone())
                } else {
                    time_window::TimeWindowMiddleware::default()
                }))
            }
            "hitl-approval" if hitl::enabled_from_env() => {
                middleware.push(Arc::new(hitl::HitlApprovalMiddleware::new(role.clone())))
            }
            "prompt-injection-shield" => middleware.push(Arc::new(
                prompt_injection_shield::PromptInjectionShieldMiddleware {
                    append_policy_to_system: false,
                },
            )),
            "skills" => middleware.push(skillogy::middleware::skills_slot(
                backend.clone(),
                &role,
                skillogy::middleware::enabled_from_env(),
            )?),
            "untrusted-output" => middleware.push(Arc::new(
                untrusted_output::UntrustedOutputMiddleware::default(),
            )),
            "sandbox-notification" => {
                if let Some(notification) = &sandbox_notification {
                    middleware.push(notification.clone());
                }
            }
            "opscontrol-notification" => {
                if let Some(notification) = &opscontrol_notification {
                    middleware.push(notification.clone());
                }
            }
            "budget" => {
                if let Some(budget) = &budget {
                    middleware.push(budget.clone());
                }
            }
            "model-override" => {
                if let Some(model_override) = &model_override {
                    middleware.push(model_override.clone());
                }
            }
            "model-fallback" => {
                if let Some(run_controls) = &run_controls {
                    middleware.push(run_controls.clone());
                }
            }
            "proxy-key-override" => {
                middleware.push(Arc::new(crate::proxy_key::ProxyKeyOverrideMiddleware));
            }
            "filesystem" => middleware.push(Arc::new(
                filesystem::DecepticonFilesystemMiddleware::new(backend.clone()),
            )),
            "subagent" => {
                let selected = subagents.take().unwrap_or_default();
                let selected = if execution_workflow {
                    selected
                        .into_iter()
                        .map(workflow::runtime::inherit_protected_state)
                        .collect()
                } else {
                    selected
                };
                if !selected.is_empty() {
                    let delegate = SubAgentMiddleware {
                        subagents: selected,
                        private_keys: vec![],
                        task_description: None,
                        fork_task: None,
                    };
                    if matches!(role.as_str(), "decepticon" | "vulnresearch") {
                        let original = delegate.tools().remove(0);
                        tools.push(crate::opplan::dispatch::planned_task_tool(
                            original,
                            backend.clone(),
                        ));
                    } else {
                        middleware.push(Arc::new(delegate));
                    }
                }
            }
            "opplan" => {
                tools.extend(crate::opplan::read::tools());
                tools.push(crate::opplan::commit::tool(backend.clone()));
                tools.push(crate::opplan::load::tool(backend.clone()));
                tools.push(crate::opplan::fact::record_tool(backend.clone()));
                tools.push(crate::opplan::fact::revoke::tool(backend.clone()));
                tools.push(crate::opplan::update::tool(backend.clone()));
                middleware.push(Arc::new(
                    crate::opplan::runtime::OpplanStateMiddleware::new(backend.clone()),
                ));
                middleware.push(Arc::new(crate::opplan::guard::OpplanCallGuardMiddleware));
            }
            "event-log" if mode.observation == GraphObservationPolicy::LegacyWorkspaceFile => {
                middleware.push(Arc::new(event_log::EventLogMiddleware::new(role.clone())))
            }
            "kg" => {
                if let Some(context) = &kg_context {
                    middleware.push(context.clone());
                }
            }
            "summarization" => {
                let mut summarization =
                    crate::run_controls::summarization::RunSummarizationMiddleware::new(
                        SummarizationMiddleware::for_model(backend.clone(), &model_info),
                    );
                if mode.observation == GraphObservationPolicy::LegacyWorkspaceFile {
                    summarization = summarization
                        .with_event_log(event_log::EventLogMiddleware::new(role.clone()));
                }
                middleware.push(Arc::new(summarization));
            }
            "patch-tool-calls" => middleware.push(Arc::new(ToolCallIdSanitizingMiddleware)),
            _ => {}
        }
    }
    if let Some(steps) = step_budget {
        middleware.push(Arc::new(
            step_budget::StepBudgetMiddleware::new(steps, 0.8)
                .map_err(|error| Fail::Py("ValueError", error))?,
        ));
    }
    create_quantum_agent(
        model,
        AgentOpts {
            name: Some(name),
            system: Some(system_message(serde_json::json!(system_prompt))),
            tools,
            middleware,
            model_info,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests;
