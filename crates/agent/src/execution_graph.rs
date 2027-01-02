use crate::{
    AgentBuild,
    agent::prompt,
    agent::{
        GraphObservationPolicy, build_agent_with_kg_observed, build_agent_with_ops_observed,
        build_delegated_agent_with_kg_observed,
    },
    attack_lookup,
    budget::{BudgetLimits, BudgetMiddleware, proxy::ProxyBudgetClient},
    kg_context::KgContextMiddleware,
    model_override::ModelOverrideMiddleware,
    research::{
        kg_candidate, kg_ingest_tool,
        kg_record::{self, Neo4jObservationStore},
        scanner,
    },
    role_models::RoleModelAssignment,
    roles,
    run_controls::RunControlsMiddleware,
    sandbox::local::LocalBindingResolver,
    sandbox_scanner, slots,
};
use quantum_agent_harness::agents::MiddlewareRef;
use quantum_agent_harness::prelude::*;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub enum GraphBackend {
    Development(BackendRef),
    Admitted(BackendRef),
}

impl GraphBackend {
    fn backend(&self) -> BackendRef {
        match self {
            Self::Development(backend) | Self::Admitted(backend) => backend.clone(),
        }
    }

    fn admitted_backend(&self) -> Option<BackendRef> {
        match self {
            Self::Development(_) => None,
            Self::Admitted(backend) => Some(backend.clone()),
        }
    }
}

#[derive(Clone)]
pub enum ApprovedPolicyMode {
    Generic,
    WorkBound(crate::work_store::Sha256Digest),
}

impl ApprovedPolicyMode {
    fn approved_roe_sha256(&self) -> Option<crate::work_store::Sha256Digest> {
        match self {
            Self::Generic => None,
            Self::WorkBound(digest) => Some(digest.clone()),
        }
    }
}

#[derive(Clone)]
pub struct SpecialistEnvironment {
    pub assignments: Arc<BTreeMap<String, RoleModelAssignment>>,
    pub model_template: OpenAiConfig,
    pub language: String,
    pub backend: GraphBackend,
    pub approved_policy_mode: ApprovedPolicyMode,
    pub bash_tools: Vec<ToolRef>,
    pub web_tools: Vec<ToolRef>,
    pub verification_tool: Option<ToolRef>,
    pub browser_tools: Vec<ToolRef>,
    pub sandbox_notification: Option<MiddlewareRef>,
    pub scanner_binding: Option<Arc<LocalBindingResolver>>,

    pub kg: Option<Arc<KgGraphServices>>,
    pub budget: BudgetEnvironment,
}

#[derive(Clone)]
pub struct CoordinatorEnvironment {
    pub specialists: SpecialistEnvironment,
    pub model: Arc<dyn ChatModel>,
    pub model_info: ModelInfo,
    pub model_config: OpenAiConfig,
    pub assignment: RoleModelAssignment,
    pub prompt: String,
    pub step_limit: usize,
    pub ops_tools: Vec<ToolRef>,
    pub ops_notification: Option<MiddlewareRef>,
    pub extra_subagents: Vec<CompiledSubAgent>,
}

impl CoordinatorEnvironment {
    pub fn build(&self) -> Result<Graph, Fail> {
        self.build_with_observation(GraphObservationPolicy::LegacyWorkspaceFile)
    }

    pub(crate) fn build_with_observation(
        &self,
        observation: GraphObservationPolicy,
    ) -> Result<Graph, Fail> {
        let mut subagents = roles::compile_standard_subagents(|spec| {
            self.specialists
                .build_delegated_with_observation(&spec.name, observation)
        })?;
        for extra in &self.extra_subagents {
            crate::blue::insert_subagent(&mut subagents, extra.clone());
        }
        let mut tools = attack_lookup::tools_for_role("decepticon");
        tools.extend(self.ops_tools.clone());
        let budget = self.specialists.budget.for_role(
            "decepticon",
            self.assignment.primary.clone(),
            self.assignment.fallbacks.clone(),
        );
        build_agent_with_ops_observed(
            AgentBuild {
                model: self.model.clone(),
                role: "decepticon".into(),
                system_prompt: self.prompt.clone(),
                backend: self.specialists.backend.backend(),
                subagents,
                tools,
                model_info: self.model_info.clone(),
                step_budget: Some(self.step_limit),
                budget,
                sandbox_notification: self.specialists.sandbox_notification.clone(),
                model_override: Some(Arc::new(ModelOverrideMiddleware::openai(
                    "decepticon".into(),
                    self.model_config.clone(),
                ))),
                run_controls: Some(Arc::new(RunControlsMiddleware::openai_with_defaults(
                    "decepticon".into(),
                    self.model_config.clone(),
                    self.assignment.fallbacks.clone(),
                ))),
            },
            self.ops_notification.clone(),
            observation,
            self.specialists.approved_policy_mode.approved_roe_sha256(),
        )
    }
}

pub struct KgGraphServices {
    pub context: MiddlewareRef,
    pub writer: Arc<Neo4jObservationStore>,
}

pub fn has_kg_slot(role: &str) -> bool {
    slots::builtin_slot_contract()
        .for_role(role)
        .is_some_and(|role_slots| role_slots.iter().any(|slot| slot == "kg"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KgToolKind {
    Record,
    Ingest,
}

pub fn kg_tool_manifest(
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

pub fn kg_prompt_notice(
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

pub fn kg_graph_services() -> Result<Option<Arc<KgGraphServices>>, String> {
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

pub fn optional_kg<T>(result: Result<Option<T>, String>) -> Option<T> {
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
pub struct BudgetEnvironment {
    limits: BudgetLimits,
    proxy: Option<Arc<ProxyBudgetClient>>,
}

impl BudgetEnvironment {
    pub fn new(model_base_url: &str, key_file: &str) -> Result<Self, String> {
        let limits = BudgetLimits::from_env();
        let proxy = limits
            .enabled()
            .then(|| ProxyBudgetClient::new(model_base_url, key_file.into()))
            .transpose()?;
        Ok(Self { limits, proxy })
    }

    pub fn for_role(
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

pub fn role_model(
    assignments: &BTreeMap<String, RoleModelAssignment>,
    template: &OpenAiConfig,
    role: &str,
) -> Result<
    (
        Arc<dyn ChatModel>,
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
    let (model, info) = crate::model_override::instantiate_openai(&config, &assignment.primary)
        .map_err(|error| error.to_string())?;
    Ok((
        crate::llm_timeout::share_openai_model(model),
        info,
        config,
        assignment,
    ))
}

impl SpecialistEnvironment {
    fn scanner_tools(&self) -> Result<Vec<ToolRef>, Fail> {
        let binding = self.scanner_binding.clone().ok_or_else(|| {
            Fail::Py(
                "RuntimeError",
                "scanner requires an admitted OpenShell workspace".into(),
            )
        })?;
        let mut tools = vec![
            sandbox_scanner::admitted_scan_shard_tool(binding),
            scanner::tool(),
            kg_candidate::lazy_neo4j_tool(),
        ];
        tools.extend(self.bash_tools.clone());
        Ok(tools)
    }

    pub fn build(&self, name: &str) -> Result<Graph, Fail> {
        self.build_with_mode(name, false, GraphObservationPolicy::LegacyWorkspaceFile)
    }

    pub fn build_delegated(&self, name: &str) -> Result<Graph, Fail> {
        self.build_delegated_with_observation(name, GraphObservationPolicy::LegacyWorkspaceFile)
    }

    pub(crate) fn build_delegated_with_observation(
        &self,
        name: &str,
        observation: GraphObservationPolicy,
    ) -> Result<Graph, Fail> {
        self.build_with_mode(name, true, observation)
    }

    fn build_with_mode(
        &self,
        name: &str,
        delegated: bool,
        observation: GraphObservationPolicy,
    ) -> Result<Graph, Fail> {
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

        if let Some(notice) = kg_prompt_notice(
            role,
            self.kg.is_some(),
            self.backend.admitted_backend().is_some(),
        ) {
            specialist_prompt.push_str("\n\n");
            specialist_prompt.push_str(notice);
        }
        let mut tools = Vec::new();
        if roles::has_workspace_verification(name) {
            tools.extend(self.verification_tool.clone());
        }
        if name == "scanner" {
            tools.extend(self.scanner_tools()?);
        } else {
            tools.extend(roles::tools_for_role(
                name,
                &self.bash_tools,
                &self.web_tools,
                &self.browser_tools,
                &self.backend.backend(),
            ));
        }
        let kg_context = if let Some(kg) = &self.kg {
            let manifest = kg_tool_manifest(role, true, self.backend.admitted_backend().is_some());
            for kind in manifest {
                let tool = match kind {
                    KgToolKind::Record => kg_record::neo4j_tool(kg.writer.clone(), role.to_owned()),
                    KgToolKind::Ingest => kg_ingest_tool::neo4j_tool(
                        self.backend
                            .admitted_backend()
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
            backend: self.backend.backend(),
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
            build_delegated_agent_with_kg_observed(
                options,
                name,
                kg_context,
                observation,
                self.approved_policy_mode.approved_roe_sha256(),
            )
        } else {
            build_agent_with_kg_observed(
                options,
                kg_context,
                observation,
                self.approved_policy_mode.approved_roe_sha256(),
            )
        }
    }

    pub fn build_vulnresearch(&self) -> Result<Graph, Fail> {
        let role = "vulnresearch";
        let (model, model_info, model_config, assignment) =
            role_model(&self.assignments, &self.model_template, role)
                .map_err(|error| Fail::Py("ValueError", error))?;
        let system_prompt = prompt::render_at(
            role,
            false,
            chrono::Utc::now(),
            &self.language,
            &assignment.primary,
            claude_compat_enabled(),
        )
        .map_err(|error| Fail::Py("ValueError", error))?;
        let roster = roles::builtin_roster();
        let subagents = roles::compile_subagents_for_parent(&roster, role, "plugins", |spec| {
            self.build_delegated(&spec.name)
        })?;
        let budget = self.budget.for_role(
            role,
            assignment.primary.clone(),
            assignment.fallbacks.clone(),
        );
        build_agent_with_kg_observed(
            AgentBuild {
                model,
                role: role.into(),
                system_prompt,
                backend: self.backend.backend(),
                subagents,
                tools: Vec::new(),
                model_info,
                step_budget: roles::default_step_budget(role),
                budget,
                sandbox_notification: None,
                model_override: Some(Arc::new(ModelOverrideMiddleware::openai(
                    role.into(),
                    model_config.clone(),
                ))),
                run_controls: Some(Arc::new(RunControlsMiddleware::openai_with_defaults(
                    role.into(),
                    model_config,
                    assignment.fallbacks,
                ))),
            },
            None,
            GraphObservationPolicy::LegacyWorkspaceFile,
            self.approved_policy_mode.approved_roe_sha256(),
        )
    }
}

pub fn claude_compat_enabled() -> bool {
    !std::env::var("DECEPTICON_CLAUDE4_COMPAT")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
}

pub fn system_prompt(model_name: &str) -> Result<String, String> {
    if let Some(path) = std::env::var("DECEPTICON_QUANTUM_PROMPT_FILE")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        return std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {path}: {error}"));
    }
    builtin_system_prompt(model_name)
}

pub(crate) fn builtin_system_prompt(model_name: &str) -> Result<String, String> {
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
