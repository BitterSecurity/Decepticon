//! Assemble one claimed work's coordinator and specialists from its admitted sandbox.

use std::{collections::BTreeMap, sync::Arc};

use quantum_agent_harness::prelude::{Fail, Graph, OpenAiConfig};

use crate::{
    GraphObservationPolicy,
    bash::work_bash_tools,
    browser::work_browser_tools,
    execution_graph::{
        ArtifactToolPolicy, BudgetEnvironment, CoordinatorEnvironment, GraphBackend,
        SpecialistEnvironment, role_model, system_prompt,
    },
    role_models::RoleModelAssignment,
    sandbox::{
        backend::{work_artifact_publisher, work_engagement_backend},
        work::WorkToolScope,
    },
    verification::work_verification_tool,
};

/// Trusted model selection supplied by the native work host, not graph state.
#[derive(Clone)]
pub struct WorkGraphConfig {
    pub assignments: Arc<BTreeMap<String, RoleModelAssignment>>,
    pub model_template: OpenAiConfig,
    pub language: String,
    pub step_limit: usize,
    /// None disables browser tools until the operator enables a provider.
    pub browser_provider: Option<String>,
    pub budget: BudgetEnvironment,
}

/// Build the API server's coordinator and specialist roles with work-owned tools.
/// The caller must supply a binding for an exact claimed work run.
pub fn build_work_graph(scope: WorkToolScope, config: WorkGraphConfig) -> Result<Graph, Fail> {
    let publisher = work_artifact_publisher(scope.clone());
    let (model, model_info, model_config, assignment) =
        role_model(&config.assignments, &config.model_template, "decepticon")
            .map_err(|error| Fail::Py("ValueError", error))?;
    let prompt =
        system_prompt(&assignment.primary).map_err(|error| Fail::Py("ValueError", error))?;
    let specialists = SpecialistEnvironment {
        assignments: config.assignments,
        model_template: config.model_template,
        language: config.language,
        backend: GraphBackend::Admitted(work_engagement_backend(scope.clone())),
        bash_tools: work_bash_tools(scope.clone()),
        web_tools: Vec::new(),
        verification_tool: Some(work_verification_tool(scope.clone())),
        browser_tools: work_browser_tools(
            scope,
            config
                .browser_provider
                .as_deref()
                .filter(|provider| !provider.trim().is_empty())
                .unwrap_or("none"),
        ),
        sandbox_notification: None,
        observation: GraphObservationPolicy::RuntimeEventsOnly,
        kg: None,
        budget: config.budget,
    };
    CoordinatorEnvironment {
        specialists,
        model,
        model_info,
        model_config,
        assignment,
        prompt,
        step_limit: config.step_limit,
        ops_tools: Vec::new(),
        ops_notification: None,
        artifact_tools: ArtifactToolPolicy::BoundWork(publisher),
    }
    .build()
}
