use std::{collections::BTreeMap, str::FromStr, sync::Arc};

use quantum_agent_harness::prelude::{Graph, OpenAiConfig, messages};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    evidence_chain,
    execution_graph::{
        ApprovedPolicyMode, BudgetEnvironment, CoordinatorEnvironment, GraphBackend,
        SpecialistEnvironment, builtin_system_prompt, role_model,
    },
    quantum_invocation::{
        QuantumGraphCatalog, QuantumInvocation, QuantumInvocationError, QuantumInvocationOperation,
        QuantumInvocationRequest, QuantumInvoker,
    },
    role_models::RoleModelAssignment,
    sandbox::{
        backend::work_engagement_backend, work_graph::WorkGraphScope,
        work_runtime::WorkRuntimeBinding,
    },
    step_budget,
    work_store::{
        BoundSandboxAuthorization, QuantumRun, RunGraphPin, RunRequestId, Sha256Digest,
        StoredGraphPin, WorkId, WorkStore,
    },
};

const WORK_GRAPH_MANIFEST: &str = include_str!("../assets/work_graph_manifest.json");
include!(concat!(env!("OUT_DIR"), "/work_graph_contract.rs"));
const MAX_RESUME_VALUE_BYTES: usize = 64 * 1024;
const APPROVED_ENGAGEMENT_INSTRUCTION: &str = "Begin the approved engagement. Read /workspace/plan/roe.json before target-facing work and stay within that scope.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkGraphManifest {
    pub(crate) graph_id: String,
    pub(crate) state_contract_version: String,
    pub(crate) prompt_revision: String,
    pub(crate) tool_contract_revision: String,
    pub(crate) middleware_revision: String,
    pub(crate) role_roster_revision: String,
    pub(crate) quantum_api_contract_version: String,
    pub(crate) observation_policy_revision: String,
}

impl WorkGraphManifest {
    pub(crate) fn pin(&self) -> Result<RunGraphPin, QuantumInvocationError> {
        let value =
            serde_json::to_value(self).map_err(|_| QuantumInvocationError::GraphResolution)?;
        let canonical = evidence_chain::canonical_json(&value)
            .map_err(|_| QuantumInvocationError::GraphResolution)?;
        RunGraphPin::new(&self.graph_id, Sha256Digest::of_bytes(canonical.as_bytes()))
            .map_err(|_| QuantumInvocationError::GraphResolution)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SupportedWorkGraph {
    WorkV1,
}

impl SupportedWorkGraph {
    pub(crate) fn manifest(self) -> Result<WorkGraphManifest, QuantumInvocationError> {
        let manifest: WorkGraphManifest = serde_json::from_str(WORK_GRAPH_MANIFEST)
            .map_err(|_| QuantumInvocationError::GraphResolution)?;
        WorkV1Builder::contract().verify_manifest(&manifest)?;
        Ok(manifest)
    }

    pub(crate) fn pin(self) -> Result<RunGraphPin, QuantumInvocationError> {
        self.manifest()?.pin()
    }

    pub(crate) fn resolve(stored: &StoredGraphPin) -> Result<Self, QuantumInvocationError> {
        let supported = Self::WorkV1;
        if stored == &StoredGraphPin::from(&supported.pin()?) {
            Ok(supported)
        } else {
            Err(QuantumInvocationError::UnsupportedGraphRevision)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WorkV1BuildContract {
    state_contract_version: &'static str,
    prompt_revision: &'static str,
    tool_contract_revision: &'static str,
    middleware_revision: &'static str,
    role_roster_revision: &'static str,
    quantum_api_contract_version: &'static str,
    root_observation: crate::agent::GraphObservationPolicy,
    delegated_observation: crate::agent::GraphObservationPolicy,
}

impl WorkV1BuildContract {
    fn verify_manifest(self, manifest: &WorkGraphManifest) -> Result<(), QuantumInvocationError> {
        if manifest.graph_id != "decepticon-work-v1"
            || manifest.state_contract_version != self.state_contract_version
            || manifest.prompt_revision != self.prompt_revision
            || manifest.tool_contract_revision != self.tool_contract_revision
            || manifest.middleware_revision != self.middleware_revision
            || manifest.role_roster_revision != self.role_roster_revision
            || manifest.quantum_api_contract_version != self.quantum_api_contract_version
            || manifest.observation_policy_revision != WORK_GRAPH_OBSERVATION_POLICY_REVISION
            || self.root_observation != self.delegated_observation
        {
            return Err(QuantumInvocationError::GraphResolution);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct WorkGraphConfig {
    assignments: Arc<BTreeMap<String, RoleModelAssignment>>,
    template: OpenAiConfig,
    language: String,
    browser_provider: String,
    budget: BudgetEnvironment,
    step_limit: usize,
}

impl WorkGraphConfig {
    pub(crate) fn new(
        base_url: String,
        key_file: String,
        assignments: BTreeMap<String, RoleModelAssignment>,
    ) -> Result<Self, String> {
        Ok(Self {
            assignments: Arc::new(assignments),
            template: OpenAiConfig::new(base_url.clone(), "unused-template-model")
                .api_key_file(key_file.clone()),
            language: std::env::var("DECEPTICON_LANGUAGE").unwrap_or_default(),
            browser_provider: std::env::var("DECEPTICON_BROWSER_PROVIDER").unwrap_or_default(),
            budget: BudgetEnvironment::new(&base_url, &key_file)?,
            step_limit: step_budget::configured_steps(
                std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref(),
            ),
        })
    }
}

pub(crate) struct WorkGraphCatalog {
    config: WorkGraphConfig,
}

struct WorkV1Builder<'a> {
    config: &'a WorkGraphConfig,
    binding: Arc<WorkRuntimeBinding>,
}

impl WorkV1Builder<'_> {
    const fn contract() -> WorkV1BuildContract {
        WorkV1BuildContract {
            state_contract_version: WORK_GRAPH_STATE_CONTRACT_VERSION,
            prompt_revision: WORK_GRAPH_PROMPT_REVISION,
            tool_contract_revision: WORK_GRAPH_TOOL_CONTRACT_REVISION,
            middleware_revision: WORK_GRAPH_MIDDLEWARE_REVISION,
            role_roster_revision: WORK_GRAPH_ROLE_ROSTER_REVISION,
            quantum_api_contract_version: WORK_GRAPH_QUANTUM_API_CONTRACT_VERSION,
            root_observation: crate::agent::GraphObservationPolicy::RuntimeEventsOnly,
            delegated_observation: crate::agent::GraphObservationPolicy::RuntimeEventsOnly,
        }
    }

    fn build(self) -> Result<Arc<Graph>, QuantumInvocationError> {
        let contract = Self::contract();
        let approved_roe_sha256 = Sha256Digest::parse(self.binding.approved_roe_sha256())
            .map_err(|_| QuantumInvocationError::GraphResolution)?;
        let scope = WorkGraphScope::new(self.binding);
        let backend = work_engagement_backend(scope.clone());
        let specialists = SpecialistEnvironment {
            assignments: self.config.assignments.clone(),
            model_template: self.config.template.clone(),
            language: self.config.language.clone(),
            backend: GraphBackend::Admitted(backend),
            approved_policy_mode: ApprovedPolicyMode::WorkBound(approved_roe_sha256),
            bash_tools: crate::bash::work_bash_tools(scope.clone()),
            web_tools: Vec::new(),
            verification_tool: Some(crate::verification::work_verification_tool(scope.clone())),
            browser_tools: crate::browser::work_browser_tools(scope, &self.config.browser_provider),
            sandbox_notification: None,
            scanner_binding: None,
            kg: None,
            budget: self.config.budget.clone(),
        };
        let (model, model_info, model_config, assignment) = role_model(
            &self.config.assignments,
            &self.config.template,
            "decepticon",
        )
        .map_err(|_| QuantumInvocationError::GraphResolution)?;
        let prompt = builtin_system_prompt(&assignment.primary)
            .map_err(|_| QuantumInvocationError::GraphResolution)?;
        CoordinatorEnvironment {
            specialists,
            model,
            model_info,
            model_config,
            assignment,
            prompt,
            step_limit: self.config.step_limit,
            ops_tools: Vec::new(),
            ops_notification: None,
            extra_subagents: Vec::new(),
        }
        .build_with_observation(contract.root_observation)
        .map(Arc::new)
        .map_err(|_| QuantumInvocationError::GraphResolution)
    }
}

impl WorkGraphCatalog {
    pub(crate) fn new(config: WorkGraphConfig) -> Arc<Self> {
        Arc::new(Self { config })
    }

    fn build_work_v1(
        &self,
        binding: Arc<WorkRuntimeBinding>,
    ) -> Result<Arc<Graph>, QuantumInvocationError> {
        WorkV1Builder {
            config: &self.config,
            binding,
        }
        .build()
    }
}

impl QuantumGraphCatalog for WorkGraphCatalog {
    fn resolve(
        &self,
        pin: &StoredGraphPin,
        runtime: Arc<WorkRuntimeBinding>,
    ) -> Result<Arc<Graph>, QuantumInvocationError> {
        match SupportedWorkGraph::resolve(pin)? {
            SupportedWorkGraph::WorkV1 => self.build_work_v1(runtime),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WorkQuantumInvokeRequest {
    Start { request_id: String },
    Retry { request_id: String },
    Resume { request_id: String, value: Value },
}

#[derive(Clone, Debug)]
pub(crate) enum WorkQuantumOperation {
    Start,
    Retry,
    Resume { value: Value },
}

impl WorkQuantumInvokeRequest {
    pub(crate) fn into_parts(
        self,
    ) -> Result<(RunRequestId, WorkQuantumOperation), WorkQuantumError> {
        let (request_id, operation) = match self {
            Self::Start { request_id } => (request_id, WorkQuantumOperation::Start),
            Self::Retry { request_id } => (request_id, WorkQuantumOperation::Retry),
            Self::Resume { request_id, value } => {
                (request_id, WorkQuantumOperation::Resume { value })
            }
        };
        Ok((
            RunRequestId::from_str(&request_id).map_err(|_| WorkQuantumError::InvalidInput)?,
            operation,
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WorkQuantumError {
    InvalidInput,
    Authorization,
    Conflict,
    DurableState,
    Invocation(QuantumInvocationError),
}

pub(crate) struct WorkQuantumRuntime {
    store: WorkStore,
    pin: RunGraphPin,
    invoker: QuantumInvoker,
}

impl WorkQuantumRuntime {
    pub(crate) fn new(store: WorkStore, pin: RunGraphPin, invoker: QuantumInvoker) -> Self {
        Self {
            store,
            pin,
            invoker,
        }
    }

    pub(crate) async fn invoke(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        request_id: RunRequestId,
        operation: WorkQuantumOperation,
    ) -> Result<QuantumInvocation, WorkQuantumError> {
        let authorization = self
            .store
            .bound_sandbox_authorization(work_id, intent_id)
            .await
            .map_err(|_| WorkQuantumError::Authorization)?;
        let operation = match operation {
            WorkQuantumOperation::Start => QuantumInvocationOperation::Start {
                input: self
                    .approved_input(&authorization)
                    .await
                    .map_err(|_| WorkQuantumError::Authorization)?,
            },
            WorkQuantumOperation::Retry => QuantumInvocationOperation::Retry {
                input: self
                    .approved_input(&authorization)
                    .await
                    .map_err(|_| WorkQuantumError::Authorization)?,
            },
            WorkQuantumOperation::Resume { value } => {
                let canonical = evidence_chain::canonical_json(&value)
                    .map_err(|_| WorkQuantumError::InvalidInput)?;
                if canonical.len() > MAX_RESUME_VALUE_BYTES {
                    return Err(WorkQuantumError::InvalidInput);
                }
                QuantumInvocationOperation::Resume { value }
            }
        };
        let run = match self
            .store
            .quantum_run_for_work(work_id)
            .await
            .map_err(|_| WorkQuantumError::DurableState)?
        {
            Some(run) => {
                if !run_matches_authorization(&run, &authorization) {
                    return Err(WorkQuantumError::Conflict);
                }
                run
            }
            None => {
                if !matches!(&operation, QuantumInvocationOperation::Start { .. }) {
                    return Err(WorkQuantumError::Invocation(
                        QuantumInvocationError::InvalidOperation,
                    ));
                }
                self.store
                    .ensure_quantum_run(&authorization, &self.pin)
                    .await
                    .map_err(|_| WorkQuantumError::DurableState)?
            }
        };
        let expected_revision = self
            .store
            .quantum_request_expected_revision(&run.id, &request_id)
            .await
            .map_err(|_| WorkQuantumError::DurableState)?
            .unwrap_or(run.revision);
        let mut invocation = self
            .invoker
            .invoke(QuantumInvocationRequest {
                run_id: run.id,
                expected_revision,
                request_id,
                operation,
            })
            .map_err(WorkQuantumError::Invocation)?;
        invocation
            .wait_until_prepared()
            .await
            .map_err(WorkQuantumError::Invocation)?;
        Ok(invocation)
    }

    async fn approved_input(
        &self,
        before: &BoundSandboxAuthorization,
    ) -> Result<Value, WorkQuantumError> {
        let sequence = before.intent.turn_sequence;
        if sequence <= 0 {
            return Err(WorkQuantumError::Authorization);
        }
        let turn = self
            .store
            .intake_timeline(&before.intent.work_id, sequence - 1, 1)
            .await
            .map_err(|_| WorkQuantumError::DurableState)?
            .and_then(|mut turns| turns.pop())
            .ok_or(WorkQuantumError::Authorization)?;
        if turn.id != before.intent.turn_id
            || turn.sequence != sequence
            || turn.state != "completed"
            || turn.assistant_content.as_deref().is_none_or(str::is_empty)
        {
            return Err(WorkQuantumError::Authorization);
        }
        let mut transcript = self
            .store
            .intake_context(&turn)
            .await
            .map_err(|_| WorkQuantumError::DurableState)?
            .into_iter()
            .map(|(role, content)| match role.as_str() {
                "user" => Ok(messages::human(&content, None)),
                "assistant" => Ok(messages::ai(content, None, &[])),
                _ => Err(WorkQuantumError::DurableState),
            })
            .collect::<Result<Vec<_>, _>>()?;
        transcript.push(messages::human(APPROVED_ENGAGEMENT_INSTRUCTION, None));
        let after = self
            .store
            .bound_sandbox_authorization(&before.intent.work_id, &before.intent.id)
            .await
            .map_err(|_| WorkQuantumError::Authorization)?;
        if !same_authorization(before, &after) {
            return Err(WorkQuantumError::Authorization);
        }
        Ok(json!({
            "messages": transcript,
            "workspace_path": "/workspace"
        }))
    }
}

fn same_authorization(
    first: &BoundSandboxAuthorization,
    second: &BoundSandboxAuthorization,
) -> bool {
    first.intent == second.intent
        && first.binding == second.binding
        && first.canonical_workspace == second.canonical_workspace
        && first.roe_document == second.roe_document
        && first.authorized_from == second.authorized_from
        && first.expires_at == second.expires_at
        && second.sampled_at < second.expires_at
}

fn run_matches_authorization(run: &QuantumRun, authorization: &BoundSandboxAuthorization) -> bool {
    run.work_id == authorization.intent.work_id
        && run.intent_id == authorization.intent.id
        && run.binding_digest == authorization.binding.binding_digest
        && run.runtime_generation == authorization.binding.runtime_generation
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        str::FromStr,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use chrono::{Duration as ChronoDuration, Utc};
    use futures::future::{BoxFuture, FutureExt};
    use quantum_agent_harness::{
        prelude::{
            BackendRef, ChatModel, CompileOpts, Fail, GenericFakeChatModel, Graph, ModelInfo,
            NodeCtx, NodeOut, Reducer, START, StateBackend, StateGraph, node_fn,
        },
        quantum_agent::checkpoint::value::BoxFut,
        quantum_agent_llm::{chat_model::ModelRequest, tool::tool_fn},
    };
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    use super::{
        SupportedWorkGraph, WORK_GRAPH_INVENTORY_FILES, WORK_GRAPH_OBSERVATION_POLICY_REVISION,
        WorkGraphManifest, WorkQuantumRuntime, WorkV1Builder,
    };
    use crate::{
        agent::{AgentBuild, GraphObservationPolicy, build_agent_with_kg_observed},
        quantum_invocation::{QuantumInvocationError, QuantumInvoker, QuantumRuntimeBackend},
        sandbox::work_runtime::WorkRuntimeKey,
        work_service::{
            WorkExecutionRuntime, WorkServiceShutdown, local_router, router_with_execution_runtime,
        },
        work_store::{
            ApprovalPreview, ExpectedTurn, PinnedSandboxImage, ProcessInstanceId, QuantumEventKind,
            QuantumRunId, QuantumRunState, SandboxBindingInput, SandboxReconciliationClaimOutcome,
            ScopeDraft, StartExecution, StoredGraphPin, WorkId, WorkStore,
        },
    };

    const SECRET: [u8; 32] = [0x42; 32];
    const IMAGE: &str = "registry.example/decepticon@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const EXPECTED_WORK_V1_REVISION: &str = include_str!("../assets/work_graph_pin.sha256");

    struct CountingModel(Arc<AtomicUsize>);

    impl ChatModel for CountingModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<std::result::Result<Value, Fail>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(quantum_agent_harness::prelude::messages::ai(
                    "ready",
                    None,
                    &[],
                ))
            }
            .boxed()
        }
    }

    struct OpplanReadModel(AtomicUsize);

    impl ChatModel for OpplanReadModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<std::result::Result<Value, Fail>> {
            let turn = self.0.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(match turn {
                    0 => quantum_agent_harness::prelude::messages::ai(
                        "",
                        None,
                        &[quantum_agent_harness::prelude::messages::ToolCall::new(
                            "list_objectives",
                            json!({}),
                            "list-1",
                        )],
                    ),
                    1 => quantum_agent_harness::prelude::messages::ai(
                        "",
                        None,
                        &[quantum_agent_harness::prelude::messages::ToolCall::new(
                            "get_objective",
                            json!({"objective_id":"OBJ-1"}),
                            "get-2",
                        )],
                    ),
                    _ => quantum_agent_harness::prelude::messages::ai("done", None, &[]),
                })
            }
            .boxed()
        }
    }

    struct ScriptedRuntimeBackend {
        keys: Mutex<VecDeque<WorkRuntimeKey>>,
        graph: Arc<Graph>,
        resolve_calls: Arc<AtomicUsize>,
    }

    impl QuantumRuntimeBackend for ScriptedRuntimeBackend {
        fn authorize<'a>(
            &'a self,
            _work_id: &'a WorkId,
            _intent_id: &'a str,
        ) -> BoxFuture<'a, Result<WorkRuntimeKey, QuantumInvocationError>> {
            async move {
                self.keys
                    .lock()
                    .expect("runtime key script")
                    .pop_front()
                    .ok_or(QuantumInvocationError::RuntimeAuthorization)
            }
            .boxed()
        }

        fn resolve<'a>(
            &'a self,
            pin: &'a StoredGraphPin,
            expected: &'a WorkRuntimeKey,
            _work_id: &'a WorkId,
            _intent_id: &'a str,
        ) -> BoxFuture<'a, Result<(WorkRuntimeKey, Arc<Graph>), QuantumInvocationError>> {
            async move {
                let key = self
                    .keys
                    .lock()
                    .expect("runtime key script")
                    .pop_front()
                    .ok_or(QuantumInvocationError::RuntimeAuthorization)?;
                if &key != expected {
                    return Err(QuantumInvocationError::RuntimeAuthorization);
                }
                self.resolve_calls.fetch_add(1, Ordering::SeqCst);
                SupportedWorkGraph::resolve(pin)?;
                Ok((key, self.graph.clone()))
            }
            .boxed()
        }
    }

    struct Fixture {
        _home: tempfile::TempDir,
        store: WorkStore,
        work_id: WorkId,
        intent_id: String,
        key: WorkRuntimeKey,
    }

    async fn fixture() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("work-quantum-route", "Assess execution.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Review the approved execution scope")
            .await
            .unwrap();
        let now = Utc::now();
        let candidate = store
            .propose_roe_draft(
                &work.id,
                &ScopeDraft {
                    client: "Synthetic client".into(),
                    authorization_reference: "AUTH-WORK-QUANTUM-1".into(),
                    start_date: (now - ChronoDuration::days(1)).date_naive().to_string(),
                    end_date: (now + ChronoDuration::days(1)).date_naive().to_string(),
                    testing_window: "UTC".into(),
                    engagement_type: "external".into(),
                    in_scope: vec!["execution.test".into()],
                    out_of_scope: vec![],
                    authorized_windows: vec![[
                        (now - ChronoDuration::hours(1)).to_rfc3339(),
                        (now + ChronoDuration::hours(1)).to_rfc3339(),
                    ]],
                    prohibited_actions: vec![],
                    permitted_actions: vec![],
                },
                &ExpectedTurn {
                    id: turn.id,
                    sequence: turn.sequence,
                },
                None,
            )
            .await
            .unwrap();
        let approval = store
            .approve_roe(
                &work.id,
                &ApprovalPreview {
                    candidate_id: candidate.id.clone(),
                    candidate_version: candidate.version,
                    turn_id: candidate.turn_id.clone(),
                    turn_sequence: candidate.turn_sequence,
                    document_sha256: candidate.document_sha256.clone(),
                    policy_sha256: candidate.policy_sha256.clone(),
                },
                "00000000-0000-4000-8000-000000000111",
            )
            .await
            .unwrap();
        let intent = store
            .claim_execution_intent(
                &work.id,
                &StartExecution {
                    client_request_id: "work-quantum-execution".into(),
                    expected_candidate_id: candidate.id,
                    expected_candidate_version: candidate.version,
                    expected_turn_id: candidate.turn_id,
                    expected_turn_sequence: candidate.turn_sequence,
                    expected_operator_action_id: approval.operator_action_id,
                    expected_roe_sha256: candidate.document_sha256,
                    expected_policy_sha256: candidate.policy_sha256,
                },
                &PinnedSandboxImage::parse(IMAGE).unwrap(),
            )
            .await
            .unwrap();
        let claim = match store.claim_sandbox_reconciliation(&work.id).await.unwrap() {
            SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
            SandboxReconciliationClaimOutcome::Admitted(_) => panic!("unexpected binding"),
        };
        let (workspace_name, sandbox_name) = claim.resource_names();
        let binding = store
            .commit_sandbox_binding(
                &claim,
                &SandboxBindingInput {
                    workspace_id: "workspace-work-quantum".into(),
                    workspace_name,
                    sandbox_id: "sandbox-work-quantum".into(),
                    sandbox_name,
                    runtime_generation: "generation-work-quantum".into(),
                    effective_policy_version: 1,
                    effective_policy_sha256: intent.policy_sha256.clone(),
                    image_evidence: Some(intent.sandbox_image.as_str().into()),
                },
            )
            .await
            .unwrap();
        store
            .bound_sandbox_authorization(&work.id, &intent.id)
            .await
            .unwrap();
        let key = WorkRuntimeKey {
            work_id: work.id.clone(),
            intent_id: intent.id.clone(),
            binding_digest: binding.binding_digest,
            runtime_generation: binding.runtime_generation,
        };
        Fixture {
            _home: home,
            store,
            work_id: work.id,
            intent_id: intent.id,
            key,
        }
    }

    fn runtime(
        fixture: &Fixture,
        keys: Vec<WorkRuntimeKey>,
        model_effects: Arc<AtomicUsize>,
        resolve_calls: Arc<AtomicUsize>,
    ) -> Arc<WorkQuantumRuntime> {
        let graph = build_agent_with_kg_observed(
            AgentBuild {
                model: Arc::new(CountingModel(model_effects)),
                role: "decepticon".into(),
                system_prompt: "Production route observation test".into(),
                backend: Arc::new(StateBackend) as BackendRef,
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: None,
                run_controls: None,
            },
            None,
            GraphObservationPolicy::RuntimeEventsOnly,
            None,
        )
        .unwrap();
        runtime_with_graph(fixture, keys, Arc::new(graph), resolve_calls)
    }

    fn runtime_with_graph(
        fixture: &Fixture,
        keys: Vec<WorkRuntimeKey>,
        graph: Arc<Graph>,
        resolve_calls: Arc<AtomicUsize>,
    ) -> Arc<WorkQuantumRuntime> {
        let backend = Arc::new(ScriptedRuntimeBackend {
            keys: Mutex::new(keys.into()),
            graph,
            resolve_calls,
        });
        let invoker = QuantumInvoker::new(
            fixture.store.clone(),
            ProcessInstanceId::new(),
            backend,
            WorkServiceShutdown::new(),
        )
        .unwrap();
        Arc::new(WorkQuantumRuntime::new(
            fixture.store.clone(),
            SupportedWorkGraph::WorkV1.pin().unwrap(),
            invoker,
        ))
    }

    fn invocation_uri(fixture: &Fixture) -> String {
        format!(
            "/v1/works/{}/execution-intents/{}/quantum-invocations",
            fixture.work_id.as_str(),
            fixture.intent_id
        )
    }

    fn post(uri: &str, body: Value, authenticated: bool) -> Request<Body> {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json");
        if authenticated {
            request = request.header("x-decepticon-work-auth", "42".repeat(32));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    async fn json(router: Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn terminal(store: &WorkStore, id: &QuantumRunId) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = store.quantum_run(id).await.unwrap().unwrap().state;
                if matches!(
                    state,
                    QuantumRunState::Completed
                        | QuantumRunState::Retryable
                        | QuantumRunState::Failed
                        | QuantumRunState::Cancelled
                        | QuantumRunState::OutcomeUnknown
                ) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_lifecycle_rejections_and_delegated_observations_keep_work_available() {
        let fixture = fixture().await;
        let authorization = fixture
            .store
            .bound_sandbox_authorization(&fixture.work_id, &fixture.intent_id)
            .await
            .unwrap();
        let unrelated = fixture
            .store
            .create_from_first_message("unrelated-loopback-work", "Keep this Work available")
            .await
            .unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let node_release = release.clone();
        let mut graph = StateGraph::new([("answer", Reducer::Last)]);
        graph
            .add_node(
                "observations",
                node_fn(move |_, context: NodeCtx| {
                    let release = node_release.clone();
                    async move {
                        context.write(json!({
                            "type": "subagent_message",
                            "agent": "\n",
                            "text": "malformed external metadata"
                        }));
                        for text in ["\0".repeat(16 * 1024), "\"\\\n界".repeat(4096)] {
                            for kind in
                                ["subagent_start", "subagent_message", "subagent_tool_result"]
                            {
                                let mut event = json!({
                                    "type": kind,
                                    "agent": "界".repeat(128),
                                    "tool": "synthetic",
                                    "args": {
                                        "password": "LOOPBACK-PRIVATE-CANARY",
                                        "z_payload": "\u{1}".repeat(4096)
                                    },
                                    "status": "error"
                                });
                                event[match kind {
                                    "subagent_start" => "prompt",
                                    "subagent_message" => "text",
                                    _ => "content",
                                }] = json!(text);
                                context.write(event);
                            }
                        }
                        release.notified().await;
                        Ok(NodeOut::Value(json!({"answer": "complete"})))
                    }
                }),
            )
            .unwrap();
        graph.add_edge(START, "observations").unwrap();
        let resolves = Arc::new(AtomicUsize::new(0));
        let backend = Arc::new(ScriptedRuntimeBackend {
            keys: Mutex::new(vec![fixture.key.clone(), fixture.key.clone()].into()),
            graph: Arc::new(graph.compile(CompileOpts::default()).unwrap()),
            resolve_calls: resolves.clone(),
        });
        let shutdown = WorkServiceShutdown::new();
        let signal = shutdown.subscribe();
        let invoker = QuantumInvoker::new(
            fixture.store.clone(),
            ProcessInstanceId::new(),
            backend,
            shutdown.clone(),
        )
        .unwrap();
        let quantum = Arc::new(WorkQuantumRuntime::new(
            fixture.store.clone(),
            SupportedWorkGraph::WorkV1.pin().unwrap(),
            invoker,
        ));
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum.clone()),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    tokio::select! {
                        _ = shutdown.requested() => {}
                        _ = stopped => {}
                    }
                })
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let endpoint = format!("http://{address}{}", invocation_uri(&fixture));
        for existing_run in [false, true] {
            if existing_run {
                fixture
                    .store
                    .ensure_quantum_run(&authorization, &SupportedWorkGraph::WorkV1.pin().unwrap())
                    .await
                    .unwrap();
            }
            for operation in ["retry", "resume"] {
                let before = fixture
                    .store
                    .quantum_run_for_work(&fixture.work_id)
                    .await
                    .unwrap();
                assert_eq!(before.is_some(), existing_run);
                let mut body = json!({
                    "operation": operation,
                    "request_id": crate::work_store::RunRequestId::new().to_string(),
                });
                if operation == "resume" {
                    body["value"] = json!("not paused");
                }
                let response = client
                    .post(&endpoint)
                    .header("x-decepticon-work-auth", "42".repeat(32))
                    .json(&body)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::CONFLICT);
                assert_eq!(
                    response.json::<Value>().await.unwrap(),
                    json!({"code": "invalid_operation"})
                );
                assert_eq!(
                    fixture
                        .store
                        .quantum_run_for_work(&fixture.work_id)
                        .await
                        .unwrap(),
                    before
                );
                assert_eq!(resolves.load(Ordering::SeqCst), 0);
                assert!(signal.borrow().is_none());
            }
        }
        let ready = fixture
            .store
            .quantum_run_for_work(&fixture.work_id)
            .await
            .unwrap()
            .unwrap();
        let start_id = crate::work_store::RunRequestId::new().to_string();
        let start = json!({"operation": "start", "request_id": start_id});
        let response = client
            .post(&endpoint)
            .header("x-decepticon-work-auth", "42".repeat(32))
            .json(&start)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let started = response.json::<Value>().await.unwrap();
        assert_eq!(started["run_id"], ready.id.to_string());
        let response = client
            .post(&endpoint)
            .header("x-decepticon-work-auth", "42".repeat(32))
            .json(&json!({
                "operation": "start",
                "request_id": crate::work_store::RunRequestId::new().to_string()
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"code": "active_run"})
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        assert!(signal.borrow().is_none());
        release.notify_one();
        terminal(&fixture.store, &ready.id).await;
        assert_eq!(
            fixture
                .store
                .quantum_run(&ready.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            QuantumRunState::Completed
        );
        let events = fixture
            .store
            .quantum_run_events(&ready.id, 0, std::num::NonZeroU16::new(32).unwrap())
            .await
            .unwrap();
        let delegated = events
            .events
            .iter()
            .filter(|event| event.payload["kind"] == "subagent")
            .collect::<Vec<_>>();
        assert_eq!(delegated.len(), 6);
        for event in delegated {
            let encoded = crate::evidence_chain::canonical_json(&event.payload).unwrap();
            assert!(encoded.len() <= crate::work_store::MAX_OBSERVATION_BYTES);
            assert_eq!(event.payload["body"]["truncated"], true);
            assert!(
                event.payload["body"]["tool_args"]
                    .as_str()
                    .unwrap()
                    .contains("***REDACTED***")
            );
            assert!(!encoded.contains("LOOPBACK-PRIVATE-CANARY"));
            assert!(!event.payload["body"]["text"].as_str().unwrap().is_empty());
            if event.payload["body"]["event"] == "subagent_tool_result" {
                assert_eq!(event.payload["body"]["status"], "error");
            }
        }
        for operation in ["start", "retry", "resume"] {
            let before = fixture.store.quantum_run(&ready.id).await.unwrap().unwrap();
            let mut body = json!({
                "operation": operation,
                "request_id": crate::work_store::RunRequestId::new().to_string(),
            });
            if operation == "resume" {
                body["value"] = json!("already complete");
            }
            let response = client
                .post(&endpoint)
                .header("x-decepticon-work-auth", "42".repeat(32))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(
                fixture.store.quantum_run(&ready.id).await.unwrap().unwrap(),
                before
            );
            assert!(signal.borrow().is_none());
        }
        // Exact bytes still replay, while reusing the ID for another operation conflicts.
        let response = client
            .post(&endpoint)
            .header("x-decepticon-work-auth", "42".repeat(32))
            .json(&start)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = client
            .post(&endpoint)
            .header("x-decepticon-work-auth", "42".repeat(32))
            .json(&json!({"operation": "retry", "request_id": start_id}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"code": "request_conflict"})
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        let response = client
            .get(format!(
                "http://{address}/v1/works/{}",
                unrelated.id.as_str()
            ))
            .header("x-decepticon-work-auth", "42".repeat(32))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            !server.is_finished(),
            "recoverable input stopped the Work listener"
        );
        assert!(signal.borrow().is_none());
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn configured_production_router_runs_pinned_graph_and_redacts_durable_events() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000121","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let run = fixture.store.quantum_run(&id).await.unwrap().unwrap();
        assert_eq!(
            run.graph,
            StoredGraphPin::from(&SupportedWorkGraph::WorkV1.pin().unwrap())
        );
        assert_eq!(model_effects.load(Ordering::SeqCst), 1);
        assert_eq!(resolves.load(Ordering::SeqCst), 1);

        let response = router
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/works/{}/execution-intents/{}/quantum-run?page_size=100",
                        fixture.work_id.as_str(),
                        fixture.intent_id
                    ))
                    .header("x-decepticon-work-auth", "42".repeat(32))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        let readback: Value = serde_json::from_slice(&body).unwrap();
        assert!(!text.contains("payload"));
        assert!(!text.contains("sha256"));
        assert!(
            readback["events"]
                .as_array()
                .is_some_and(|events| !events.is_empty())
        );
        let events = readback["events"].as_array().expect("events");
        assert!(
            events
                .iter()
                .any(|event| event["content"]["type"] == "ai_message"
                    && event["content"]["content"] == "ready"),
            "{readback}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["content"]["type"] == "status"
                    && event["content"]["status"] == "completed"),
            "{readback}"
        );
        assert!(!fixture._home.path().join("workspace/events.jsonl").exists());
    }

    async fn read_run(router: Router, fixture: &Fixture) -> Value {
        let response = router
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/works/{}/execution-intents/{}/quantum-run?page_size=100",
                        fixture.work_id.as_str(),
                        fixture.intent_id
                    ))
                    .header("x-decepticon-work-auth", "42".repeat(32))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quantum_run_readback_carries_tool_question_and_budget_content() {
        let fixture = fixture().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let model = GenericFakeChatModel::new([
            quantum_agent_harness::prelude::messages::ai(
                "",
                None,
                &[quantum_agent_harness::prelude::messages::ToolCall::new(
                    "read_file",
                    json!({}),
                    "call-1",
                )],
            ),
            quantum_agent_harness::prelude::messages::ai("tool finished", None, &[]),
        ]);
        let graph = build_agent_with_kg_observed(
            AgentBuild {
                model: Arc::new(model),
                role: "decepticon".into(),
                system_prompt: "Tool content test".into(),
                backend: Arc::new(StateBackend) as BackendRef,
                subagents: vec![],
                tools: vec![
                    tool_fn(
                        "read_file",
                        "Read a file for testing.",
                        json!({"type":"object","properties":{}}),
                        {
                            let calls = calls.clone();
                            move |_, _| {
                                let calls = calls.clone();
                                async move {
                                    calls.fetch_add(1, Ordering::SeqCst);
                                    Ok::<_, Fail>("scope file")
                                }
                            }
                        },
                    )
                    .into_ref(),
                ],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: None,
                run_controls: None,
            },
            None,
            GraphObservationPolicy::RuntimeEventsOnly,
            None,
        )
        .unwrap();
        let quantum = runtime_with_graph(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            Arc::new(graph),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000122","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let readback = read_run(router, &fixture).await;
        let events = readback["events"].as_array().unwrap();
        assert!(
            events
                .iter()
                .any(|event| event["content"]["type"] == "tool_result"
                    && event["content"]["content"] == "scope file"),
            "{readback}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let paused = self::fixture().await;
        let mut graph = StateGraph::new([("answer", Reducer::Last)]);
        graph
            .add_node(
                "pause",
                node_fn(|_, context: NodeCtx| async move {
                    context.write(json!({
                        "type": "budget_usage",
                        "spent_usd": 0.35,
                        "cap_usd": 0.5,
                        "used_pct": 70.0
                    }));
                    context.interrupt(json!({
                        "type": "ask_user_question",
                        "id": "ask-1",
                        "question": "Choose the engagement mode",
                        "header": "Mode",
                        "options": [{"label": "Internal", "description": "Internal only"}],
                        "multi_select": false,
                        "allow_other": true
                    }))?;
                    Ok(NodeOut::Value(json!({"answer": "ok"})))
                }),
            )
            .unwrap();
        graph.add_edge(START, "pause").unwrap();
        let quantum = runtime_with_graph(
            &paused,
            vec![paused.key.clone(), paused.key.clone()],
            Arc::new(graph.compile(CompileOpts::default()).unwrap()),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            paused.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&paused),
                json!({"request_id":"00000000-0000-4000-8000-000000000123","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if paused.store.quantum_run(&id).await.unwrap().unwrap().state
                    == QuantumRunState::Paused
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let readback = read_run(router, &paused).await;
        let events = readback["events"].as_array().unwrap();
        assert_eq!(readback["status"], "paused");
        assert!(
            events
                .iter()
                .any(|event| event["content"]["type"] == "budget"
                    && event["content"]["used_pct"] == "70"),
            "{readback}"
        );
        assert!(
            events.iter().any(|event| {
                event["content"]["type"] == "ask_user_question"
                    && event["content"]["questions"][0]["question"] == "Choose the engagement mode"
                    && event["content"]["questions"][0]["header"] == "Mode"
                    && event["content"]["questions"][0]["options"][0]["label"] == "Internal"
                    && event["content"]["questions"][0]["multi_select"] == false
                    && event["content"]["questions"][0]["allow_other"] == true
            }),
            "{readback}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quantum_run_readback_carries_subagent_and_time_window_content() {
        let paused = fixture().await;
        let mut graph = StateGraph::new([("answer", Reducer::Last)]);
        graph
            .add_node(
                "pause",
                node_fn(|_, context: NodeCtx| async move {
                    context.write(json!({
                        "type": "subagent_message",
                        "agent": "recon",
                        "text": "Recon specialist reply"
                    }));
                    context.interrupt(json!({
                        "kind": "decepticon.time_window",
                        "code": "BLACKOUT_WINDOW",
                        "detail": "falls inside blackout window",
                        "workspace_path": "/secret/workspace"
                    }))?;
                    Ok(NodeOut::Value(json!({"answer": "ok"})))
                }),
            )
            .unwrap();
        graph.add_edge(START, "pause").unwrap();
        let quantum = runtime_with_graph(
            &paused,
            vec![paused.key.clone(), paused.key.clone()],
            Arc::new(graph.compile(CompileOpts::default()).unwrap()),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            paused.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&paused),
                json!({"request_id":"00000000-0000-4000-8000-000000000124","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if paused.store.quantum_run(&id).await.unwrap().unwrap().state
                    == QuantumRunState::Paused
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let readback = read_run(router, &paused).await;
        let events = readback["events"].as_array().unwrap();
        assert!(
            events.iter().any(|event| {
                event["content"]["type"] == "subagent_message"
                    && event["content"]["agent"] == "recon"
                    && event["content"]["content"] == "Recon specialist reply"
            }),
            "{readback}"
        );
        assert!(
            events.iter().any(|event| {
                event["content"]["type"] == "status"
                    && event["content"]["kind"] == "decepticon.time_window"
                    && event["content"]["code"] == "BLACKOUT_WINDOW"
                    && event["content"]["detail"] == "falls inside blackout window"
            }),
            "{readback}"
        );
        assert!(
            events
                .iter()
                .all(|event| event["content"]["type"] != "ask_user_question"),
            "{readback}"
        );
        assert!(
            !readback.to_string().contains("/secret/workspace"),
            "{readback}"
        );
    }

    #[tokio::test]
    async fn production_endpoint_rejects_client_authority_fields() {
        let fixture = fixture().await;
        let quantum = runtime(
            &fixture,
            vec![],
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        for forbidden in ["graph", "binding", "workspace_path", "run_opts"] {
            let mut body =
                json!({"request_id":"00000000-0000-4000-8000-000000000122","operation":"start"});
            body[forbidden] = json!("client-controlled");
            let (status, response) =
                json(router.clone(), post(&invocation_uri(&fixture), body, true)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{forbidden}: {response}");
            assert_eq!(response, json!({"code":"invalid_input"}));
        }
    }

    #[tokio::test]
    async fn canonical_manifest_pin_is_known_and_unsupported_stored_pin_is_not_dispatched() {
        let fixture = fixture().await;
        let source_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for (path, expected) in WORK_GRAPH_INVENTORY_FILES {
            let bytes = std::fs::read(source_root.join(path)).unwrap();
            assert_eq!(
                format!("{:x}", Sha256::digest(bytes)),
                *expected,
                "stale Work graph source inventory entry: {path}"
            );
        }
        let supported = SupportedWorkGraph::WorkV1.manifest().unwrap();
        let contract = WorkV1Builder::contract();
        assert_eq!(
            contract.root_observation,
            GraphObservationPolicy::RuntimeEventsOnly
        );
        assert_eq!(
            contract.delegated_observation,
            GraphObservationPolicy::RuntimeEventsOnly
        );
        assert_eq!(
            supported.observation_policy_revision,
            WORK_GRAPH_OBSERVATION_POLICY_REVISION
        );
        assert_eq!(
            supported.pin().unwrap().revision_sha256().as_str(),
            EXPECTED_WORK_V1_REVISION.trim()
        );
        let changed = WorkGraphManifest {
            tool_contract_revision: "work-binding-tools-v2".into(),
            ..supported.clone()
        };
        assert_ne!(supported.pin().unwrap(), changed.pin().unwrap());
        let authorization = fixture
            .store
            .bound_sandbox_authorization(&fixture.work_id, &fixture.intent_id)
            .await
            .unwrap();
        let run = fixture
            .store
            .ensure_quantum_run(&authorization, &changed.pin().unwrap())
            .await
            .unwrap();
        let reopened = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(
            reopened.graph,
            StoredGraphPin::from(&changed.pin().unwrap())
        );
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router,
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000125","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{started}");
        assert_eq!(started, json!({"code": "execution_unavailable"}));
        terminal(&fixture.store, &run.id).await;
        let rejected = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(rejected.state, QuantumRunState::Retryable);
        assert_eq!(rejected.graph, reopened.graph);
        assert_eq!(model_effects.load(Ordering::SeqCst), 0);
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(100).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events.events.last().map(|event| event.kind),
            Some(QuantumEventKind::FailedBeforeDispatch)
        );
        assert_eq!(
            events.events.last().unwrap().payload["reason"],
            "graph_resolution_failed"
        );
    }

    #[tokio::test]
    async fn second_attach_binding_change_closes_claim_before_graph_resolution() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let resolves = Arc::new(AtomicUsize::new(0));
        let mut changed = fixture.key.clone();
        changed.runtime_generation = "generation-revoked".into();
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), changed],
            model_effects.clone(),
            resolves.clone(),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router,
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000123","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{started}");
        assert_eq!(started, json!({"code": "authorization_not_live"}));
        let id = fixture
            .store
            .quantum_run_for_work(&fixture.work_id)
            .await
            .unwrap()
            .unwrap()
            .id;
        terminal(&fixture.store, &id).await;
        let run = fixture.store.quantum_run(&id).await.unwrap().unwrap();
        assert_eq!(run.state, QuantumRunState::Retryable);
        assert_eq!(model_effects.load(Ordering::SeqCst), 0);
        assert_eq!(resolves.load(Ordering::SeqCst), 0);
        let events = fixture
            .store
            .quantum_run_events(&id, 0, std::num::NonZeroU16::new(100).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events.events.last().map(|event| event.kind),
            Some(QuantumEventKind::FailedBeforeDispatch)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_and_local_routes_share_runtime_and_idempotent_request() {
        let fixture = fixture().await;
        let model_effects = Arc::new(AtomicUsize::new(0));
        let quantum = runtime(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            model_effects.clone(),
            Arc::new(AtomicUsize::new(0)),
        );
        let execution = WorkExecutionRuntime::default().with_quantum_runtime(quantum);
        let http = router_with_execution_runtime(fixture.store.clone(), SECRET, execution.clone());
        let local = local_router(fixture.store.clone(), None, execution);
        let body = json!({"request_id":"00000000-0000-4000-8000-000000000124","operation":"start"});
        let (http_status, http_view) =
            json(http, post(&invocation_uri(&fixture), body.clone(), true)).await;
        assert_eq!(http_status, StatusCode::OK, "{http_view}");
        let id = QuantumRunId::from_str(http_view["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let (local_status, local_view) =
            json(local, post(&invocation_uri(&fixture), body, false)).await;
        assert_eq!(local_status, StatusCode::OK, "{local_view}");
        assert_eq!(http_view["run_id"], local_view["run_id"]);
        assert_eq!(model_effects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn work_start_three_turn_opplan_read_passes_recursion_limit() {
        let fixture = fixture().await;
        let graph = build_agent_with_kg_observed(
            AgentBuild {
                model: Arc::new(OpplanReadModel(AtomicUsize::new(0))),
                role: "decepticon".into(),
                system_prompt: "OPPLAN read recursion".into(),
                backend: Arc::new(StateBackend) as BackendRef,
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: None,
                run_controls: None,
            },
            None,
            GraphObservationPolicy::RuntimeEventsOnly,
            None,
        )
        .unwrap();
        let quantum = runtime_with_graph(
            &fixture,
            vec![fixture.key.clone(), fixture.key.clone()],
            Arc::new(graph),
            Arc::new(AtomicUsize::new(0)),
        );
        let router = router_with_execution_runtime(
            fixture.store.clone(),
            SECRET,
            WorkExecutionRuntime::default().with_quantum_runtime(quantum),
        );
        let (status, started) = json(
            router.clone(),
            post(
                &invocation_uri(&fixture),
                json!({"request_id":"00000000-0000-4000-8000-000000000125","operation":"start"}),
                true,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = QuantumRunId::from_str(started["run_id"].as_str().unwrap()).unwrap();
        terminal(&fixture.store, &id).await;
        let readback = read_run(router, &fixture).await;
        let events = readback["events"].as_array().unwrap();
        assert!(
            events.iter().any(|event| {
                event["content"]["type"] == "tool_result"
                    && event["content"]["content"]
                        == "No objectives defined yet. Use `commit_opplan` to create a versioned DAG."
            }),
            "{readback}"
        );
        assert!(
            events.iter().any(|event| {
                event["content"]["type"] == "tool_result"
                    && event["content"]["content"]
                        == "Objective 'OBJ-1' not found. Available: none (use commit_opplan first)"
            }),
            "{readback}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["content"]["type"] == "ai_message"
                    && event["content"]["content"] == "done"),
            "{readback}"
        );
    }
}
