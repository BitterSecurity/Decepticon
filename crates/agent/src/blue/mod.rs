mod budget;
pub mod defense;
mod persist;
mod rule_match;
mod tap;
pub mod tools;

use std::{collections::BTreeMap, sync::Arc};

use quantum_agent_harness::agents::{
    AgentOpts, MiddlewareRef, ModelInfo, create_quantum_agent, system_message,
};
use quantum_agent_harness::prelude::*;

use crate::{
    prompt_injection_shield::PromptInjectionShieldMiddleware, role_models::RoleModelAssignment,
    roles, tool_call_ids::ToolCallIdSanitizingMiddleware,
    untrusted_output::UntrustedOutputMiddleware,
};

pub use budget::{DEFAULT_BUDGET_TOKENS, TokenBudgetMiddleware, configured_budget_tokens};

pub const GRAPH_ID: &str = "autobot";
pub const RECURSION_LIMIT: usize = 120;
pub const SUBAGENT_PRIORITY: i32 = 90;
pub const SUBAGENT_DESCRIPTION: &str = "AutoBot — independent read-only defender. Investigates live local \
target telemetry and the always-on monitor's incidents, then reports \
evidence and uncertainty. No bash or containment tools.";
pub const PROMPT: &str = include_str!("../../assets/autobot.md");
pub const MISSING_MODEL: &str = "Blue requires DECEPTICON_BLUE_MODEL or AUTOBOT_MODEL";

/// Start-time Blue gate. `On` is exactly `DECEPTICON_ENABLE_BLUE=1`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlueEnable {
    Off,
    On { model_name: String },
}

impl BlueEnable {
    pub fn from_env() -> Result<Self, String> {
        Self::parse(
            std::env::var("DECEPTICON_ENABLE_BLUE").ok().as_deref(),
            std::env::var("DECEPTICON_BLUE_MODEL").ok().as_deref(),
            std::env::var("AUTOBOT_MODEL").ok().as_deref(),
        )
    }

    pub fn parse(
        enable: Option<&str>,
        blue_model: Option<&str>,
        autobot_model: Option<&str>,
    ) -> Result<Self, String> {
        if enable.map(str::trim) != Some("1") {
            return Ok(Self::Off);
        }
        let model_name = nonempty(blue_model)
            .or_else(|| nonempty(autobot_model))
            .ok_or_else(|| MISSING_MODEL.to_owned())?;
        Ok(Self::On { model_name })
    }

    pub fn is_on(&self) -> bool {
        matches!(self, Self::On { .. })
    }
}

fn nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub fn build_graph(
    assignments: &BTreeMap<String, RoleModelAssignment>,
    template: &OpenAiConfig,
    model_name: &str,
) -> Result<Graph, Fail> {
    let assignment = assignments.get(GRAPH_ID).ok_or_else(|| {
        Fail::Py(
            "ValueError",
            format!("no model assignment for role {GRAPH_ID}"),
        )
    })?;
    let mut config = template.clone();
    config.model = model_name.to_owned();
    config.temperature = Some(assignment.temperature);
    let (model, model_info) = crate::model_override::instantiate_openai(&config, model_name)?;
    build_graph_with_model(crate::llm_timeout::share_openai_model(model), model_info)
}

pub fn build_graph_with_model(
    model: Arc<dyn ChatModel>,
    model_info: ModelInfo,
) -> Result<Graph, Fail> {
    create_quantum_agent(
        model,
        AgentOpts {
            name: Some(GRAPH_ID.into()),
            system: Some(system_message(serde_json::json!(PROMPT))),
            tools: tools::tools(),
            middleware: middleware(&model_info),
            model_info,
            ..Default::default()
        },
    )
}

fn middleware(model_info: &ModelInfo) -> Vec<MiddlewareRef> {
    let backend: BackendRef = Arc::new(StateBackend);
    vec![
        Arc::new(UntrustedOutputMiddleware::default()),
        Arc::new(PromptInjectionShieldMiddleware {
            append_policy_to_system: false,
        }),
        Arc::new(TokenBudgetMiddleware::from_env()),
        Arc::new(
            crate::run_controls::summarization::RunSummarizationMiddleware::new(
                SummarizationMiddleware::for_model(backend, model_info),
            ),
        ),
        Arc::new(ToolCallIdSanitizingMiddleware),
    ]
}

pub fn compile_subagent(
    assignments: &BTreeMap<String, RoleModelAssignment>,
    template: &OpenAiConfig,
    model_name: &str,
) -> Result<CompiledSubAgent, Fail> {
    let graph = build_graph(assignments, template, model_name)?;
    Ok(CompiledSubAgent::new(
        GRAPH_ID,
        SUBAGENT_DESCRIPTION,
        Arc::new(graph),
    ))
}

pub fn insert_subagent(subagents: &mut Vec<CompiledSubAgent>, autobot: CompiledSubAgent) {
    subagents.push(autobot);
    subagents.sort_by(|left, right| {
        subagent_priority(&left.name)
            .cmp(&subagent_priority(&right.name))
            .then_with(|| left.name.cmp(&right.name))
    });
}

fn subagent_priority(name: &str) -> i32 {
    if name == GRAPH_ID {
        return SUBAGENT_PRIORITY;
    }
    roles::builtin_roster()
        .specs
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.priority)
        .unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_harness::prelude::{GenericFakeChatModel, messages};

    #[test]
    fn enable_flag_is_exactly_one_and_on_requires_a_blue_model() {
        assert_eq!(
            BlueEnable::parse(None, Some("blue-model"), None).unwrap(),
            BlueEnable::Off
        );
        assert_eq!(
            BlueEnable::parse(Some("0"), Some("blue-model"), None).unwrap(),
            BlueEnable::Off
        );
        assert_eq!(
            BlueEnable::parse(Some("true"), Some("blue-model"), None).unwrap(),
            BlueEnable::Off
        );
        assert_eq!(
            BlueEnable::parse(Some("1"), Some("compose-blue"), Some("standalone")).unwrap(),
            BlueEnable::On {
                model_name: "compose-blue".into()
            }
        );
        assert_eq!(
            BlueEnable::parse(Some("1"), Some("  "), Some("standalone")).unwrap(),
            BlueEnable::On {
                model_name: "standalone".into()
            }
        );
        assert_eq!(
            BlueEnable::parse(Some("1"), None, None).unwrap_err(),
            MISSING_MODEL
        );
        assert_eq!(
            BlueEnable::parse(Some("1"), Some(""), Some("")).unwrap_err(),
            MISSING_MODEL
        );
    }

    #[test]
    fn prompt_matches_the_pin_identity_and_readonly_contract() {
        assert!(PROMPT.contains("<IDENTITY>"));
        assert!(PROMPT.to_ascii_lowercase().contains("read-only"));
        assert!(PROMPT.to_ascii_lowercase().contains("untrusted"));
        assert_eq!(RECURSION_LIMIT, 120);
    }

    #[test]
    fn compiled_graph_uses_the_five_sensor_tools_and_skips_step_budget() {
        let graph = build_graph_with_model(
            Arc::new(GenericFakeChatModel::new([messages::ai(
                "ready",
                None,
                &[],
            )])),
            ModelInfo::default(),
        )
        .expect("autobot graph");
        assert!(graph.nodes.contains_key("tools"));
        let names = tools::tools()
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "blue_sensor_scan",
                "blue_sensor_events",
                "blue_sensor_search",
                "blue_sensor_timeline",
                "blue_sensor_body",
            ]
        );
        assert!(
            graph
                .nodes
                .contains_key("TokenBudgetMiddleware.after_model"),
            "pin token budget is missing: {:?}",
            graph.nodes.keys().collect::<Vec<_>>()
        );
        assert!(
            graph
                .nodes
                .contains_key("ToolCallIdSanitizingMiddleware.before_agent"),
            "pin patch-tool-calls is missing: {:?}",
            graph.nodes.keys().collect::<Vec<_>>()
        );
        assert!(
            !graph.nodes.keys().any(|name| name.contains("StepBudget")),
            "pin autobot does not attach step budget: {:?}",
            graph.nodes.keys().collect::<Vec<_>>()
        );
        assert!(
            !graph.nodes.keys().any(|name| name.contains("bash")),
            "autobot tools stay read-only"
        );
    }
}
