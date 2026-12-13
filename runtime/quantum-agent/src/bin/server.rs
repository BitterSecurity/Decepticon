use std::{collections::BTreeMap, sync::Arc};

#[cfg(unix)]
use decepticon_quantum_runtime::opscontrol::{self, OpsClient, OpsNotificationMiddleware};
use decepticon_quantum_runtime::{
    AgentBuild,
    agent::prompt,
    bash::admitted_bash_tools,
    browser::admitted_browser_tools,
    budget::{BudgetLimits, BudgetMiddleware, proxy::ProxyBudgetClient},
    build_agent, build_agent_with_ops, build_autohunt_agent, build_delegated_agent,
    model_override::ModelOverrideMiddleware,
    operator_api, planning,
    role_models::{RoleModelAssignment, RoleModelCatalog},
    roles,
    run_controls::RunControlsMiddleware,
    sandbox::{
        backend::admitted_engagement_backend, local::LocalBindingResolver,
        public_web::PublicWebSandbox, roe::PolicyOptions,
    },
    sandbox_notification::SandboxNotificationMiddleware,
    step_budget, verification,
    web::public_web_tools,
};
use openshell_sdk::{ClientConfig, OpenShellClient, ServiceStatus};
use quantum_agent_api::launch::Setup;
use quantum_agent_harness::agents::MiddlewareRef;
use quantum_agent_harness::prelude::*;

#[derive(Clone)]
struct SpecialistEnvironment {
    assignments: Arc<BTreeMap<String, RoleModelAssignment>>,
    model_template: OpenAiConfig,
    language: String,
    backend: BackendRef,
    bash_tools: Vec<ToolRef>,
    web_tools: Vec<ToolRef>,
    verification_tool: Option<ToolRef>,
    browser_tools: Vec<ToolRef>,
    sandbox_notification: Option<MiddlewareRef>,
    budget: BudgetEnvironment,
}

#[derive(Clone)]
struct BudgetEnvironment {
    limits: BudgetLimits,
    proxy: Option<Arc<ProxyBudgetClient>>,
}

impl BudgetEnvironment {
    fn new(model_base_url: &str, key_file: &str) -> Result<Self, String> {
        let limits = BudgetLimits::from_env();
        let proxy = limits
            .enabled()
            .then(|| ProxyBudgetClient::new(model_base_url, key_file.into()))
            .transpose()?;
        Ok(Self { limits, proxy })
    }

    fn for_role(
        &self,
        role: &str,
        primary: String,
        default_fallbacks: Vec<String>,
    ) -> Option<MiddlewareRef> {
        self.proxy.as_ref().map(|proxy| {
            Arc::new(BudgetMiddleware::new(
                self.limits,
                role.into(),
                primary,
                default_fallbacks,
                proxy.spend_reader(),
                proxy.pricing_verifier(),
            )) as MiddlewareRef
        })
    }
}

fn role_model(
    assignments: &BTreeMap<String, RoleModelAssignment>,
    template: &OpenAiConfig,
    role: &str,
) -> Result<
    (
        Arc<ChatOpenAi>,
        ModelInfo,
        OpenAiConfig,
        RoleModelAssignment,
    ),
    String,
> {
    let assignment = assignments
        .get(role)
        .ok_or_else(|| format!("no model assignment for role {role}"))?
        .clone();
    let mut config = template.clone();
    config.model = assignment.primary.clone();
    config.temperature = Some(assignment.temperature);
    let (model, info) = decepticon_quantum_runtime::model_override::instantiate_openai(
        &config,
        &assignment.primary,
    )
    .map_err(|error| error.to_string())?;
    let model = Arc::new(model);
    Ok((model, info, config, assignment))
}

struct OpenShellGraphTools {
    backend: BackendRef,
    bash: Vec<ToolRef>,
    web: Vec<ToolRef>,
    verification: ToolRef,
    browser: Vec<ToolRef>,
    notification: MiddlewareRef,
}

impl SpecialistEnvironment {
    fn build(&self, name: &str) -> Result<Graph, Fail> {
        self.build_with_mode(name, false)
    }

    fn build_delegated(&self, name: &str) -> Result<Graph, Fail> {
        self.build_with_mode(name, true)
    }

    fn build_with_mode(&self, name: &str, delegated: bool) -> Result<Graph, Fail> {
        let role = roles::graph_role(name);
        let (model, model_info, model_config, assignment) =
            role_model(&self.assignments, &self.model_template, role)
                .map_err(|error| Fail::Py("ValueError", error))?;
        let has_bash = roles::has_bash(name) && !self.bash_tools.is_empty();
        let specialist_prompt = prompt::render_at(
            name,
            has_bash,
            chrono::Utc::now(),
            &self.language,
            &assignment.primary,
            claude_compat_enabled(),
        )
        .map_err(|error| Fail::Py("ValueError", error))?;

        let mut tools = Vec::new();
        if roles::has_workspace_verification(name) {
            tools.extend(self.verification_tool.clone());
        }
        tools.extend(roles::tools_for_role(
            name,
            &self.bash_tools,
            &self.web_tools,
            &self.browser_tools,
            &self.backend,
        ));

        let budget = self.budget.for_role(
            role,
            assignment.primary.clone(),
            assignment.fallbacks.clone(),
        );

        let options = AgentBuild {
            model,
            role: role.into(),
            system_prompt: specialist_prompt,
            backend: self.backend.clone(),
            subagents: vec![],
            tools,
            model_info,
            step_budget: roles::default_step_budget(name),
            budget,
            sandbox_notification: if name == "detector" {
                None
            } else {
                self.sandbox_notification.clone()
            },
            model_override: Some(Arc::new(ModelOverrideMiddleware::openai(
                role.into(),
                model_config.clone(),
            ))),
            run_controls: Some(Arc::new(RunControlsMiddleware::openai_with_defaults(
                role.into(),
                model_config,
                assignment.fallbacks,
            ))),
        };
        if delegated {
            build_delegated_agent(options, name)
        } else {
            build_agent(options)
        }
    }
}

fn claude_compat_enabled() -> bool {
    !std::env::var("DECEPTICON_CLAUDE4_COMPAT")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
}

fn system_prompt(model_name: &str) -> Result<String, String> {
    if let Some(path) = std::env::var("DECEPTICON_QUANTUM_PROMPT_FILE")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        return std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {path}: {error}"));
    }
    let language = std::env::var("DECEPTICON_LANGUAGE").unwrap_or_default();
    prompt::render_at(
        "decepticon",
        false,
        chrono::Utc::now(),
        &language,
        model_name,
        claude_compat_enabled(),
    )
}

fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{name} must be set"))
}

fn openshell_graph_tools() -> Result<Option<OpenShellGraphTools>, String> {
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if endpoint.is_empty() {
        return Ok(None);
    }
    let gateway = if endpoint.contains("://") {
        endpoint
    } else {
        format!("http://{endpoint}")
    };
    let config = ClientConfig::new(gateway);
    // `main_with` calls graph setup inside its multithreaded Tokio runtime.
    let client = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async move {
            let client = OpenShellClient::connect(config)
                .await
                .map_err(|error| format!("OpenShell gateway connection failed: {error}"))?;
            let health = client
                .health()
                .await
                .map_err(|error| format!("OpenShell gateway health request failed: {error}"))?;
            if health.status != ServiceStatus::Healthy {
                return Err(format!(
                    "OpenShell gateway is not healthy: {:?}",
                    health.status
                ));
            }
            Ok(client)
        })
    })?;
    let workspace = std::env::var("DECEPTICON_OPENSHELL_WORKSPACE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    let image = std::env::var("DECEPTICON_OPENSHELL_IMAGE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let public_web_image = std::env::var("DECEPTICON_PUBLIC_WEB_IMAGE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let public_web = Arc::new(PublicWebSandbox::new(
        client.clone(),
        workspace.clone(),
        public_web_image,
    )?);
    let resolver = Arc::new(LocalBindingResolver::new(
        client,
        workspace,
        image,
        PolicyOptions::from_environment()?,
    )?);
    Ok(Some(OpenShellGraphTools {
        backend: admitted_engagement_backend(resolver.clone()),
        bash: admitted_bash_tools(resolver.clone()),

        web: public_web_tools(public_web),
        verification: verification::admitted_tool(resolver.clone()),

        browser: admitted_browser_tools(
            resolver.clone(),
            &std::env::var("DECEPTICON_BROWSER_PROVIDER").unwrap_or_default(),
        ),

        notification: Arc::new(SandboxNotificationMiddleware::admitted(resolver)),
    }))
}

fn main() {
    let step_limit =
        step_budget::configured_steps(std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref());
    // Quantum API reads this process default for runs without an explicit
    // recursion_limit. Set it before the server starts any worker threads.
    unsafe {
        std::env::set_var(
            "QUANTUM_AGENT_DEFAULT_RECURSION_LIMIT",
            step_budget::effective_recursion_limit(step_limit).to_string(),
        );
    }
    quantum_agent_api::launch::main_with(|setup: &mut Setup| {
        setup.routes(operator_api::routes());
        let base_url = required("DECEPTICON_QUANTUM_MODEL_BASE_URL")?;
        let key_file = required("DECEPTICON_QUANTUM_MODEL_KEY_FILE")?;
        if std::fs::read_to_string(&key_file)
            .ok()
            .is_none_or(|key| key.trim().is_empty())
        {
            return Err(format!(
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE is missing, unreadable or empty: {key_file}"
            ));
        }
        if [
            "DECEPTICON_FORCED_MODEL",
            "DECEPTICON_DESKTOP_MODEL",
            "DECEPTICON_QUANTUM_MODEL",
        ]
        .iter()
        .all(|key| {
            std::env::var(key)
                .ok()
                .is_none_or(|model| model.trim().is_empty())
        }) && std::env::var("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE").as_deref() != Ok("litellm")
        {
            return Err("role profile aliases require DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm with a LiteLLM proxy endpoint and registered routes".into());
        }
        let assignments =
            Arc::new(RoleModelCatalog::builtin().resolve(&|key| std::env::var(key).ok())?);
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
        ) = openshell_graph_tools()?
            .map(|tools| {
                (
                    tools.backend,
                    tools.bash,
                    tools.web,
                    Some(tools.verification),
                    tools.browser,
                    Some(tools.notification),
                )
            })
            .unwrap_or_else(|| {
                (
                    Arc::new(StateBackend),
                    Vec::new(),
                    Vec::new(),
                    None,
                    Vec::new(),
                    None,
                )
            });
        let specialist_environment = SpecialistEnvironment {
            assignments: assignments.clone(),
            model_template: template.clone(),
            language: language.clone(),
            backend: backend.clone(),
            bash_tools: specialist_bash_tools,
            web_tools: specialist_web_tools,
            verification_tool,
            browser_tools: specialist_browser_tools,
            sandbox_notification: sandbox_notification.clone(),
            budget: budget.clone(),
        };
        let planning_root = std::env::var("DECEPTICON_QUANTUM_PLANNING_ROOT")
            .unwrap_or_else(|_| "/workspace".into());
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
        let autohunt_graph = planning_graph.clone();
        setup.graph("soundwave", move || planning_graph("soundwave"))?;
        setup.graph("autohunt", move || autohunt_graph("autohunt"))?;
        let roster = roles::builtin_roster();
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
        setup.graph("decepticon", move || {
            let subagents = roles::compile_standard_subagents(|spec| {
                specialist_environment.build_delegated(&spec.name)
            })?;
            #[cfg(unix)]
            let ops_tools = opscontrol
                .as_ref()
                .map(|client| opscontrol::tools(client.clone()))
                .unwrap_or_default();
            #[cfg(not(unix))]
            let ops_tools = Vec::new();
            let mut coordinator_tools =
                decepticon_quantum_runtime::attack_lookup::tools_for_role("decepticon");
            coordinator_tools.extend(ops_tools);
            let coordinator_budget = budget.for_role(
                "decepticon",
                coordinator_assignment.primary.clone(),
                coordinator_assignment.fallbacks.clone(),
            );
            build_agent_with_ops(
                AgentBuild {
                    model: model.clone(),
                    role: "decepticon".into(),
                    system_prompt: prompt.clone(),
                    backend: backend.clone(),
                    subagents,
                    tools: coordinator_tools,
                    model_info: model_info.clone(),
                    step_budget: Some(step_limit),
                    budget: coordinator_budget,
                    sandbox_notification: sandbox_notification.clone(),
                    model_override: Some(Arc::new(ModelOverrideMiddleware::openai(
                        "decepticon".into(),
                        model_config.clone(),
                    ))),
                    run_controls: Some(Arc::new(RunControlsMiddleware::openai_with_defaults(
                        "decepticon".into(),
                        model_config.clone(),
                        coordinator_assignment.fallbacks.clone(),
                    ))),
                },
                ops_notification.clone(),
            )
        })?;
        Ok(())
    });
}
