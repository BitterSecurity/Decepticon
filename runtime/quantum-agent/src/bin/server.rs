use std::sync::Arc;

#[cfg(unix)]
use decepticon_quantum_runtime::opscontrol::{self, OpsClient, OpsNotificationMiddleware};
use decepticon_quantum_runtime::{
    AgentBuild,
    agent::{intake, prompt},
    assistant_limits,
    bash::admitted_bash_tools,
    blue,
    browser::admitted_browser_tools,
    build_agent, build_autohunt_agent, dc_v1,
    engagement_backend::EngagementBackend,
    execution_graph::{
        ApprovedPolicyMode, BudgetEnvironment, CoordinatorEnvironment, GraphBackend,
        SpecialistEnvironment, claude_compat_enabled, kg_graph_services, optional_kg, role_model,
        system_prompt,
    },
    model_override::ModelOverrideMiddleware,
    model_route, operator_api, planning, roles,
    run_controls::RunControlsMiddleware,
    runtime_bundles::selected_runtime_bundles,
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

struct OpenShellGraphTools {
    backend: BackendRef,
    bash: Vec<ToolRef>,
    web: Vec<ToolRef>,
    verification: ToolRef,
    browser: Vec<ToolRef>,
    notification: MiddlewareRef,
    binding: Arc<LocalBindingResolver>,
}

fn development_state_backend() -> BackendRef {
    Arc::new(EngagementBackend::development_state())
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
        .filter(|value| !value.trim().is_empty())
        .or_else(|| image.clone());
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

        notification: Arc::new(SandboxNotificationMiddleware::admitted(resolver.clone())),
        binding: resolver,
    }))
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("provenance") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|_| {
                eprintln!("model route runtime is unavailable");
                std::process::exit(1);
            });
        match runtime.block_on(decepticon_quantum_runtime::model_provenance::capture_line(
            &|key| std::env::var(key).ok(),
        )) {
            Ok(line) => {
                println!("{line}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    let healthcheck = std::env::args().nth(1).as_deref() == Some("healthcheck");
    let api_auth = if healthcheck {
        None
    } else {
        let token = match decepticon_quantum_runtime::api_auth::server_token() {
            Ok(token) => token,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        };
        let host = decepticon_quantum_runtime::api_auth::requested_host_from(
            &std::env::args().skip(1).collect::<Vec<_>>(),
            |key| std::env::var(key).ok(),
        );
        let allow_unauthenticated =
            decepticon_quantum_runtime::api_auth::allow_unauthenticated_from(|key| {
                std::env::var(key).ok()
            });
        if let Err(error) = decepticon_quantum_runtime::api_auth::enforce_bind_auth(
            &host,
            token.is_some(),
            allow_unauthenticated,
        ) {
            eprintln!("{error}");
            std::process::exit(2);
        }
        if let Err(error) =
            decepticon_quantum_runtime::api_auth::configure_http_defaults(token.is_some())
        {
            eprintln!("{error}");
            std::process::exit(2);
        }
        token.map(decepticon_quantum_runtime::api_auth::build_auth)
    };
    let step_limit =
        step_budget::configured_steps(std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref());
    // Quantum API reads this process default for runs without an explicit
    // recursion_limit. Set it before the server starts any worker threads.
    unsafe {
        std::env::set_var(
            "QUANTUM_AGENT_DEFAULT_RECURSION_LIMIT",
            step_budget::effective_recursion_limit(step_limit, None).to_string(),
        );
    }
    let route = (|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "model route runtime is unavailable".to_owned())?;
        runtime.block_on(model_route::resolve(
            &|key| std::env::var(key).ok(),
            healthcheck,
        ))
    })();
    quantum_agent_api::launch::main_with(move |setup: &mut Setup| {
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
            operator_api::routes(setup.graphs.ids()).merge(dc_v1::routes(dc_v1::loopback_base())),
        );
        assistant_limits::spawn_seed(limits);
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::development_state_backend;
    use decepticon_quantum_runtime::execution_graph::{
        KgToolKind, has_kg_slot, kg_prompt_notice, kg_tool_manifest, optional_kg,
    };
    use quantum_agent_harness::backends::BackendCx;
    use quantum_agent_harness::prelude::{BackendRef, StateBackend};
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn development_state_files_are_scoped_to_each_work() {
        let backend = development_state_backend();
        let mut first = BackendCx::new(&json!({"workspace_path": "/workspace/run-a"}), None, None);
        let written = backend
            .write(&mut first, "/workspace/plan/note.txt", "first")
            .await;
        assert!(written.error.is_none());
        assert_eq!(written.path.as_deref(), Some("/workspace/plan/note.txt"));
        let first_key = first
            .pending
            .keys()
            .find(|key| key.ends_with("/plan/note.txt"))
            .expect("first work file key")
            .clone();
        assert!(first_key.starts_with("/workspace/.decepticon-dev-state/"));
        assert!(!first.pending.contains_key("/workspace/plan/note.txt"));

        let mut second = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-b", "files": first.pending}),
            None,
            None,
        );
        let other = backend
            .read(&mut second, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("second work read");
        assert!(other.content.is_none());
        assert!(other.error.is_some());
        assert!(
            backend
                .write(&mut second, "/workspace/plan/note.txt", "second")
                .await
                .error
                .is_none()
        );
        let second_key = second
            .pending
            .keys()
            .find(|key| key.ends_with("/plan/note.txt"))
            .expect("second work file key")
            .clone();
        assert!(second_key.starts_with("/workspace/.decepticon-dev-state/"));
        assert_ne!(first_key, second_key);
        let own = backend
            .read(&mut second, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("own read");
        assert_eq!(own.content.as_deref(), Some("second"));
        assert!(second.files.contains_key(&first_key));
        assert!(second.files.contains_key(&second_key));
        let mut resumed_first = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-a", "files": second.files}),
            None,
            None,
        );
        let original = backend
            .read(&mut resumed_first, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("resumed first read");
        assert_eq!(original.content.as_deref(), Some("first"));
        let listing = backend
            .ls(&mut resumed_first, "/workspace/plan")
            .await
            .expect("first listing");
        assert!(listing.error.is_none());
        let entries = listing.entries.expect("first plan entries");
        assert!(
            entries
                .iter()
                .any(|entry| entry.path == "/workspace/plan/note.txt")
        );
        assert!(entries.iter().all(|entry| {
            entry.path.starts_with("/workspace/plan/") && !entry.path.contains("/workspace/run-b/")
        }));
    }

    #[tokio::test]
    async fn development_state_does_not_claim_legacy_unscoped_files() {
        let backend = development_state_backend();
        let raw: BackendRef = Arc::new(StateBackend);
        let mut old = BackendCx::new(&json!({"workspace_path": "/workspace/run-a"}), None, None);
        let written = raw
            .write(&mut old, "/workspace/plan/old.txt", "legacy")
            .await;
        assert!(written.error.is_none());
        assert!(old.pending.contains_key("/workspace/plan/old.txt"));
        let mut cx = BackendCx::new(
            &json!({"workspace_path": "/workspace/run-a", "files": old.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut cx, "/workspace/plan/old.txt", 0, 2000)
            .await
            .expect("legacy read");
        assert!(read.content.is_none());
        assert!(read.error.is_some());
    }

    #[tokio::test]
    async fn development_state_parent_work_cannot_read_nested_work() {
        let backend = development_state_backend();
        let mut child = BackendCx::new(&json!({"workspace_path": "/workspace/a/b"}), None, None);
        assert!(
            backend
                .write(&mut child, "/workspace/plan/secret.txt", "child")
                .await
                .error
                .is_none()
        );
        let mut parent = BackendCx::new(
            &json!({"workspace_path": "/workspace/a", "files": child.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut parent, "/workspace/b/plan/secret.txt", 0, 2000)
            .await
            .expect("parent read");
        assert!(
            read.content.is_none(),
            "parent read a nested work's content"
        );
        assert!(read.error.is_some());
        let child_key = child
            .files
            .keys()
            .find(|key| key.ends_with("/plan/secret.txt"))
            .expect("child storage key")
            .clone();
        let direct_probe = backend
            .read(&mut parent, &child_key, 0, 2000)
            .await
            .expect("direct storage key probe");
        assert!(direct_probe.content.is_none());
        assert!(direct_probe.error.is_some());
    }

    #[tokio::test]
    async fn development_state_shared_root_cannot_read_nested_work() {
        let backend = development_state_backend();
        let mut child = BackendCx::new(&json!({"workspace_path": "/workspace/a"}), None, None);
        assert!(
            backend
                .write(&mut child, "/workspace/plan/secret.txt", "child")
                .await
                .error
                .is_none()
        );
        let mut root = BackendCx::new(
            &json!({"workspace_path": "/workspace", "files": child.pending}),
            None,
            None,
        );
        let read = backend
            .read(&mut root, "/workspace/a/plan/secret.txt", 0, 2000)
            .await
            .expect("root read");
        assert!(read.content.is_none(), "root read a nested work's content");
        assert!(read.error.is_some());
    }

    #[tokio::test]
    async fn development_state_rejects_missing_work_identity() {
        let backend = development_state_backend();
        let mut cx = BackendCx::new(&json!({}), None, None);
        let written = backend
            .write(&mut cx, "/workspace/plan/note.txt", "unbound")
            .await;
        assert!(
            written
                .error
                .as_deref()
                .unwrap()
                .contains("No engagement workspace")
        );
        assert!(cx.pending.is_empty());
        let read = backend
            .read(&mut cx, "/workspace/plan/note.txt", 0, 2000)
            .await
            .expect("unbound read");
        assert!(read.content.is_none());
        assert!(
            read.error
                .as_deref()
                .unwrap()
                .contains("No engagement workspace")
        );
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
