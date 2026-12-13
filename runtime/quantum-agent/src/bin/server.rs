use std::{collections::BTreeMap, sync::Arc};

#[cfg(unix)]
use decepticon_quantum_runtime::opscontrol::{self, OpsClient, OpsNotificationMiddleware};
use decepticon_quantum_runtime::{
    AgentBuild,
    agent::prompt,
    bash::admitted_bash_tools,
    browser::admitted_browser_tools,
    budget::{BudgetLimits, BudgetMiddleware, proxy::ProxyBudgetClient},
    build_agent, build_agent_with_kg, build_agent_with_ops, build_autohunt_agent,
    build_delegated_agent_with_kg,
    kg_context::KgContextMiddleware,
    model_override::ModelOverrideMiddleware,
    operator_api, planning,
    research::{
        kg_ingest_tool,
        kg_record::{self, Neo4jObservationStore},
    },
    role_models::{RoleModelAssignment, RoleModelCatalog},
    roles,
    run_controls::RunControlsMiddleware,
    sandbox::{
        backend::admitted_engagement_backend, local::LocalBindingResolver,
        public_web::PublicWebSandbox, roe::PolicyOptions,
    },
    sandbox_notification::SandboxNotificationMiddleware,
    slots, step_budget, verification,
    web::public_web_tools,
};
use openshell_sdk::{ClientConfig, ClientIdentity, OpenShellClient, ServiceStatus};
use quantum_agent_api::launch::Setup;
use quantum_agent_harness::agents::MiddlewareRef;
use quantum_agent_harness::prelude::*;

#[derive(Clone)]
struct SpecialistEnvironment {
    assignments: Arc<BTreeMap<String, RoleModelAssignment>>,
    model_template: OpenAiConfig,
    language: String,
    backend: BackendRef,
    admitted_backend: Option<BackendRef>,
    bash_tools: Vec<ToolRef>,
    web_tools: Vec<ToolRef>,
    verification_tool: Option<ToolRef>,
    browser_tools: Vec<ToolRef>,
    sandbox_notification: Option<MiddlewareRef>,

    kg: Option<Arc<KgGraphServices>>,
    budget: BudgetEnvironment,
}

struct KgGraphServices {
    context: MiddlewareRef,
    writer: Arc<Neo4jObservationStore>,
}

fn has_kg_slot(role: &str) -> bool {
    slots::builtin_slot_contract()
        .for_role(role)
        .is_some_and(|role_slots| role_slots.iter().any(|slot| slot == "kg"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KgToolKind {
    Record,
    Ingest,
}

fn kg_tool_manifest(
    role: &str,
    kg_configured: bool,
    admitted_backend: bool,
) -> &'static [KgToolKind] {
    if !has_kg_slot(role) || !kg_configured {
        &[]
    } else if admitted_backend {
        &[KgToolKind::Record, KgToolKind::Ingest]
    } else {
        &[KgToolKind::Record]
    }
}

fn kg_prompt_notice(
    role: &str,
    kg_configured: bool,
    admitted_backend: bool,
) -> Option<&'static str> {
    if !has_kg_slot(role) {
        None
    } else if !kg_configured {
        Some(
            "<RUNTIME_TOOL_AVAILABILITY>KG context, kg_record, and kg_ingest are unavailable because Neo4j is unavailable. Do not claim that graph observations were saved.</RUNTIME_TOOL_AVAILABILITY>",
        )
    } else if !admitted_backend {
        Some(
            "<RUNTIME_TOOL_AVAILABILITY>kg_record is available. kg_ingest is unavailable because no admitted OpenShell workspace backend is configured. Do not claim that scanner artifacts were ingested.</RUNTIME_TOOL_AVAILABILITY>",
        )
    } else {
        None
    }
}

fn kg_graph_services() -> Result<Option<Arc<KgGraphServices>>, String> {
    let configured = [
        "DECEPTICON_NEO4J_URI",
        "DECEPTICON_NEO4J_USER",
        "DECEPTICON_NEO4J_PASSWORD",
        "DECEPTICON_NEO4J_DATABASE",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some());
    if !configured {
        return Ok(None);
    }
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let writer = Arc::new(Neo4jObservationStore::from_env().await?);
            let context = Arc::new(KgContextMiddleware::from_env().await?);
            Ok(Some(Arc::new(KgGraphServices { context, writer })))
        })
    })
}

fn optional_kg<T>(result: Result<Option<T>, String>) -> Option<T> {
    match result {
        Ok(kg) => kg,
        Err(error) => {
            let reason = match error.as_str() {
                "missing required DECEPTICON_NEO4J_URI" => "DECEPTICON_NEO4J_URI is missing",
                "missing required DECEPTICON_NEO4J_USER" => "DECEPTICON_NEO4J_USER is missing",
                "missing required DECEPTICON_NEO4J_PASSWORD" => {
                    "DECEPTICON_NEO4J_PASSWORD is missing"
                }
                _ => "Neo4j initialization failed",
            };
            eprintln!("KG slot skipped: {reason}");
            None
        }
    }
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
        let mut specialist_prompt = prompt::render_at(
            name,
            has_bash,
            chrono::Utc::now(),
            &self.language,
            &assignment.primary,
            claude_compat_enabled(),
        )
        .map_err(|error| Fail::Py("ValueError", error))?;

        if let Some(notice) =
            kg_prompt_notice(role, self.kg.is_some(), self.admitted_backend.is_some())
        {
            specialist_prompt.push_str("\n\n");
            specialist_prompt.push_str(notice);
        }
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
        let kg_context = if let Some(kg) = &self.kg {
            let manifest = kg_tool_manifest(role, true, self.admitted_backend.is_some());
            for kind in manifest {
                let tool = match kind {
                    KgToolKind::Record => kg_record::neo4j_tool(kg.writer.clone(), role.to_owned()),
                    KgToolKind::Ingest => kg_ingest_tool::neo4j_tool(
                        self.admitted_backend
                            .clone()
                            .expect("ingest manifest requires admitted backend"),
                        kg.writer.clone(),
                        role.to_owned(),
                    ),
                }
                .map_err(|error| Fail::Py("ValueError", error))?;
                tools.push(tool);
            }
            if manifest.is_empty() {
                None
            } else {
                Some(kg.context.clone())
            }
        } else {
            None
        };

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
            build_delegated_agent_with_kg(options, name, kg_context)
        } else {
            build_agent_with_kg(options, kg_context)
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

const OPENSHELL_TLS_DIR_ENV: &str = "DECEPTICON_OPENSHELL_TLS_DIR";

/// Gateway client settings, with the mTLS client bundle when one is configured.
///
/// The compose stack's gateway rejects unauthenticated calls, so a configured
/// but incomplete bundle is an error, never a silent plaintext fallback.
fn openshell_client_config(
    endpoint: &str,
    tls_dir: Option<std::ffi::OsString>,
) -> Result<ClientConfig, String> {
    let tls_dir = tls_dir
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from);
    let scheme = if tls_dir.is_some() { "https" } else { "http" };
    let gateway = if endpoint.contains("://") {
        endpoint.to_owned()
    } else {
        format!("{scheme}://{endpoint}")
    };
    let mut config = ClientConfig::new(gateway);
    if let Some(dir) = tls_dir {
        if config.gateway.starts_with("http://") {
            return Err(format!(
                "{OPENSHELL_TLS_DIR_ENV} is set but the OpenShell endpoint is plaintext http://"
            ));
        }
        let read = |name: &str| {
            std::fs::read(dir.join(name)).map_err(|error| {
                format!(
                    "{OPENSHELL_TLS_DIR_ENV}={} is missing {name}: {error}",
                    dir.display()
                )
            })
        };
        config.ca_cert = Some(read("ca.crt")?);
        config.client_identity = Some(ClientIdentity::new(read("tls.crt")?, read("tls.key")?));
    }
    Ok(config)
}

fn openshell_graph_tools() -> Result<Option<OpenShellGraphTools>, String> {
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if endpoint.is_empty() {
        return Ok(None);
    }
    let config = openshell_client_config(&endpoint, std::env::var_os(OPENSHELL_TLS_DIR_ENV))?;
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
            admitted_backend,
            specialist_bash_tools,
            specialist_web_tools,
            verification_tool,
            specialist_browser_tools,
            sandbox_notification,
        ) = openshell_graph_tools()?
            .map(|tools| {
                (
                    tools.backend.clone(),
                    Some(tools.backend),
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
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                    Vec::new(),
                    None,
                )
            });
        let kg = optional_kg(kg_graph_services());
        let specialist_environment = SpecialistEnvironment {
            assignments: assignments.clone(),
            model_template: template.clone(),
            language: language.clone(),
            backend: backend.clone(),
            admitted_backend,
            bash_tools: specialist_bash_tools,
            web_tools: specialist_web_tools,
            verification_tool,
            browser_tools: specialist_browser_tools,
            sandbox_notification: sandbox_notification.clone(),
            kg,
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
        setup.routes(operator_api::routes(setup.graphs.ids()));
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::{
        KgToolKind, has_kg_slot, kg_prompt_notice, kg_tool_manifest, openshell_client_config,
        optional_kg,
    };

    fn write_bundle(dir: &std::path::Path, names: &[&str]) {
        for name in names {
            std::fs::write(dir.join(name), format!("PEM {name}")).expect("bundle file");
        }
    }

    #[test]
    fn openshell_client_presents_the_mtls_bundle_over_https() {
        let dir = tempfile::tempdir().expect("bundle dir");
        write_bundle(dir.path(), &["ca.crt", "tls.crt", "tls.key"]);

        let config = openshell_client_config(
            "host.docker.internal:8080",
            Some(dir.path().as_os_str().to_owned()),
        )
        .expect("config");

        assert_eq!(config.gateway, "https://host.docker.internal:8080");
        assert_eq!(config.ca_cert.as_deref(), Some(b"PEM ca.crt".as_slice()));
        let identity = config.client_identity.expect("client identity");
        assert_eq!(identity.certificate, b"PEM tls.crt");
    }

    #[test]
    fn openshell_client_refuses_an_incomplete_bundle() {
        for missing in ["ca.crt", "tls.crt", "tls.key"] {
            let dir = tempfile::tempdir().expect("bundle dir");
            let present: Vec<&str> = ["ca.crt", "tls.crt", "tls.key"]
                .into_iter()
                .filter(|name| *name != missing)
                .collect();
            write_bundle(dir.path(), &present);
            let error = openshell_client_config(
                "host.docker.internal:8080",
                Some(dir.path().as_os_str().to_owned()),
            )
            .err()
            .expect("incomplete bundle must fail");
            assert!(error.contains(missing), "{error}");
        }
    }

    #[test]
    fn openshell_client_refuses_plaintext_with_a_bundle() {
        let dir = tempfile::tempdir().expect("bundle dir");
        write_bundle(dir.path(), &["ca.crt", "tls.crt", "tls.key"]);
        let error = openshell_client_config(
            "http://host.docker.internal:8080",
            Some(dir.path().as_os_str().to_owned()),
        )
        .err()
        .expect("plaintext endpoint with a bundle must fail");
        assert!(error.contains("plaintext"), "{error}");
    }

    #[test]
    fn openshell_client_without_a_bundle_is_unchanged() {
        let config = openshell_client_config("127.0.0.1:8080", None).expect("config");
        assert_eq!(config.gateway, "http://127.0.0.1:8080");
        assert!(config.ca_cert.is_none());
        assert!(config.client_identity.is_none());
    }

    #[test]
    fn only_standard_kg_roles_receive_the_slot() {
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert!(has_kg_slot(role), "missing KG slot for {role}");
        }
        for role in [
            "decepticon",
            "recon",
            "soundwave",
            "scanner",
            "vulnresearch",
        ] {
            assert!(!has_kg_slot(role), "unexpected KG slot for {role}");
        }
    }

    #[test]
    fn admitted_backend_and_neo4j_select_both_kg_tools_for_slot_roles() {
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert_eq!(
                kg_tool_manifest(role, true, true),
                &[KgToolKind::Record, KgToolKind::Ingest],
                "KG tool selection for {role}",
            );
            assert!(kg_prompt_notice(role, true, true).is_none());
            assert_eq!(kg_tool_manifest(role, true, false), &[KgToolKind::Record]);
            assert!(
                kg_prompt_notice(role, true, false)
                    .unwrap()
                    .contains("kg_ingest is unavailable"),
            );
            assert!(kg_tool_manifest(role, false, true).is_empty());
            assert!(
                kg_prompt_notice(role, false, true)
                    .unwrap()
                    .contains("kg_record, and kg_ingest are unavailable"),
            );
        }
        for role in [
            "decepticon",
            "recon",
            "scanner",
            "vulnresearch",
            "soundwave",
        ] {
            assert!(kg_tool_manifest(role, true, true).is_empty());
            assert!(kg_prompt_notice(role, true, true).is_none());
        }
    }

    #[test]
    fn unavailable_neo4j_omits_kg_tools_and_context_for_slot_roles() {
        let kg = optional_kg::<()>(Err("missing required DECEPTICON_NEO4J_USER".into()));
        assert!(kg.is_none());
        for role in ["analyst", "contract_auditor", "ad_operator"] {
            assert!(kg_tool_manifest(role, kg.is_some(), true).is_empty());
            assert!(
                kg_prompt_notice(role, kg.is_some(), true)
                    .unwrap()
                    .contains("Neo4j is unavailable")
            );
        }
    }
}
