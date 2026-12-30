//! Register Quantum graphs and API routes for the server process.

use std::sync::Arc;

use super::{development_state_backend, openshell::openshell_graph_tools};
#[cfg(unix)]
use decepticon_quantum_runtime::opscontrol::{self, OpsClient, OpsNotificationMiddleware};
use decepticon_quantum_runtime::{
    AgentBuild,
    agent::{intake, prompt},
    assistant_limits, blue, build_agent, build_autohunt_agent, dc_v1,
    execution_graph::{
        ApprovedPolicyMode, BudgetEnvironment, CoordinatorEnvironment, GraphBackend,
        SpecialistEnvironment, claude_compat_enabled, kg_graph_services, optional_kg, role_model,
        system_prompt,
    },
    model_override::ModelOverrideMiddleware,
    model_route::ResolvedModelRoute,
    operator_api, planning, roles,
    run_controls::RunControlsMiddleware,
    runtime_bundles::selected_runtime_bundles,
};
use quantum_agent_api::{auth::Auth, launch::Setup};
use quantum_agent_harness::agents::MiddlewareRef;
use quantum_agent_harness::prelude::*;

pub(super) fn configure(
    setup: &mut Setup,
    api_auth: Option<Auth>,
    route: Result<ResolvedModelRoute, String>,
    step_limit: usize,
) -> Result<(), String> {
    if let Some(auth) = api_auth {
        setup.auth(auth);
    }
    let selected = selected_runtime_bundles()?;
    let route = route?;
    let blue = blue::BlueEnable::from_env()?;
    let base_url = route.base_url;
    let key_file = route.key_file;
    let assignments = Arc::new(route.assignments);
    let budget = BudgetEnvironment::new(&base_url, &key_file)?;
    let template = OpenAiConfig::new(base_url, "unused-template-model").api_key_file(key_file);
    let (model, model_info, model_config, coordinator_assignment) =
        role_model(&assignments, &template, "decepticon")?;
    let prompt = system_prompt(&coordinator_assignment.primary)?;
    let language = std::env::var("DECEPTICON_LANGUAGE").unwrap_or_default();
    #[cfg(unix)]
    let opscontrol = OpsClient::from_env()
        .map_err(|error| format!("cannot configure opscontrol socket: {error}"))?;
    #[cfg(unix)]
    let opscontrol = opscontrol.map(Arc::new);
    let (
        backend,
        specialist_bash_tools,
        specialist_web_tools,
        verification_tool,
        specialist_browser_tools,
        sandbox_notification,
        scanner_binding,
    ) = openshell_graph_tools()?
        .map(|tools| {
            (
                GraphBackend::Admitted(tools.backend),
                tools.bash,
                tools.web,
                Some(tools.verification),
                tools.browser,
                Some(tools.notification),
                Some(tools.binding),
            )
        })
        .unwrap_or_else(|| {
            (
                GraphBackend::Development(development_state_backend()),
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                None,
                None,
            )
        });
    let selected = selected.require_admitted_plugins(scanner_binding.is_some())?;
    let intake_model = model.clone();
    let intake_model_info = model_info.clone();
    setup.graph(intake::GRAPH_ID, move || {
        intake::build_intake_agent(intake_model.clone(), intake_model_info.clone())
    })?;
    setup.describe(
        intake::GRAPH_ID,
        "Decepticon engagement intake without execution tools",
    );
    let kg = optional_kg(kg_graph_services());
    let specialist_environment = SpecialistEnvironment {
        assignments: assignments.clone(),
        model_template: template.clone(),
        language: language.clone(),
        backend,
        approved_policy_mode: ApprovedPolicyMode::Generic,
        bash_tools: specialist_bash_tools,
        web_tools: specialist_web_tools,
        verification_tool,
        browser_tools: specialist_browser_tools,
        sandbox_notification: sandbox_notification.clone(),
        scanner_binding,
        kg,
        budget: budget.clone(),
    };
    let planning_root =
        std::env::var("DECEPTICON_QUANTUM_PLANNING_ROOT").unwrap_or_else(|_| "/workspace".into());
    let planning_assignments = assignments.clone();
    let planning_template = template.clone();
    let planning_language = language.clone();
    let planning_budget = budget.clone();
    let planning_graph = move |graph_name: &'static str| {
        let role = roles::graph_role(graph_name);
        let (planning_model, planning_model_info, planning_model_config, planning_assignment) =
            role_model(&planning_assignments, &planning_template, role)
                .map_err(|error| Fail::Py("ValueError", error))?;
        let (planning_backend, marker_backend) =
            planning::local_backend::local_backends(&planning_root)
                .map_err(|error| Fail::Py("ValueError", error))?;
        let planning_prompt = prompt::render_at(
            graph_name,
            false,
            chrono::Utc::now(),
            &planning_language,
            &planning_assignment.primary,
            claude_compat_enabled(),
        )
        .map_err(|error| Fail::Py("ValueError", error))?;
        let budget = planning_budget.for_role(
            role,
            planning_assignment.primary.clone(),
            planning_assignment.fallbacks.clone(),
        );
        let options = AgentBuild {
            model: planning_model.clone(),
            role: role.into(),
            system_prompt: planning_prompt,
            backend: planning_backend.clone(),
            subagents: vec![],
            tools: vec![
                planning::ask_user::tool(),
                planning::complete::tool(planning_backend, marker_backend),
            ],
            model_info: planning_model_info.clone(),
            step_budget: Some(200),
            budget,
            sandbox_notification: None,
            model_override: Some(Arc::new(ModelOverrideMiddleware::openai(
                role.into(),
                planning_model_config.clone(),
            ))),
            run_controls: Some(Arc::new(RunControlsMiddleware::openai_with_defaults(
                role.into(),
                planning_model_config,
                planning_assignment.fallbacks,
            ))),
        };
        if graph_name == "autohunt" {
            build_autohunt_agent(options)
        } else {
            build_agent(options)
        }
    };
    let roster = roles::builtin_roster();
    if selected.standard {
        let autohunt_graph = planning_graph.clone();
        setup.graph("soundwave", move || planning_graph("soundwave"))?;
        setup.graph("autohunt", move || autohunt_graph("autohunt"))?;
        for spec in roles::for_parent(&roster.specs, "decepticon", &["standard"]) {
            let graph_id = spec.name.clone();
            let role_name = graph_id.clone();
            let environment = specialist_environment.clone();
            setup.graph(&graph_id, move || environment.build(&role_name))?;
            setup.describe(&graph_id, &spec.description);
        }
        #[cfg(unix)]
        let ops_notification = opscontrol.as_ref().map(|client| {
            Arc::new(OpsNotificationMiddleware::new(client.clone())) as MiddlewareRef
        });
        #[cfg(not(unix))]
        let ops_notification: Option<MiddlewareRef> = None;
        #[cfg(unix)]
        let ops_tools = opscontrol
            .as_ref()
            .map(|client| opscontrol::tools(client.clone()))
            .unwrap_or_default();
        #[cfg(not(unix))]
        let ops_tools = Vec::new();
        let extra_subagents = match &blue {
            blue::BlueEnable::On { model_name } => {
                match blue::compile_subagent(&assignments, &template, model_name) {
                    Ok(subagent) => vec![subagent],
                    Err(error) => {
                        eprintln!(
                            "Blue subagent factory failed for {model_name}; leaving the Red graph running: {error}"
                        );
                        Vec::new()
                    }
                }
            }
            blue::BlueEnable::Off => Vec::new(),
        };
        let coordinator = CoordinatorEnvironment {
            specialists: specialist_environment.clone(),
            model,
            model_info,
            model_config,
            assignment: coordinator_assignment,
            prompt,
            step_limit,
            ops_tools,
            ops_notification,
            extra_subagents,
        };
        setup.graph("decepticon", move || coordinator.build())?;
    }
    if let blue::BlueEnable::On { model_name } = &blue {
        let autobot_assignments = assignments.clone();
        let autobot_template = template.clone();
        let autobot_model = model_name.clone();
        setup.graph(blue::GRAPH_ID, move || {
            blue::build_graph(&autobot_assignments, &autobot_template, &autobot_model)
        })?;
        setup.describe(blue::GRAPH_ID, blue::SUBAGENT_DESCRIPTION);
    }
    if selected.plugins {
        for spec in roles::for_parent(&roster.specs, "vulnresearch", &["plugins"]) {
            let graph_id = spec.name.clone();
            let role_name = graph_id.clone();
            let environment = specialist_environment.clone();
            setup.graph(&graph_id, move || environment.build(&role_name))?;
            setup.describe(&graph_id, &spec.description);
        }
        let environment = specialist_environment.clone();
        setup.graph("vulnresearch", move || environment.build_vulnresearch())?;
    }
    let mut limits = assistant_limits::graph_limits(&setup.graphs, step_limit);
    if setup.graphs.ids().iter().any(|id| id == blue::GRAPH_ID) {
        limits.insert(blue::GRAPH_ID.into(), blue::RECURSION_LIMIT);
    }
    setup.routes(
        operator_api::routes(setup.graphs.ids()).merge(dc_v1::routes(
            dc_v1::loopback_base(),
            dc_v1::roe::RoeApprovals::from_env()?,
        )),
    );
    assistant_limits::spawn_seed(limits);
    Ok(())
}
