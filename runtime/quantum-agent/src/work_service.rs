//! Authenticated Work state, OpenShell admission, and guarded runtime attachment.

use std::{str::FromStr, sync::Arc};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use crate::quantum_invocation::{
    LiveQuantumRuntimeBackend, QuantumInvocationStatus, QuantumInvoker,
};
use crate::sandbox::work_reconciliation::ReconcileOutcome;
pub use crate::sandbox::work_reconciliation::ReconciliationRunner;
pub use crate::sandbox::work_runtime::WorkRuntimeRegistry;
use crate::work_intake::IntakeEngine;
use crate::work_quantum::{
    SupportedWorkGraph, WorkGraphCatalog, WorkGraphConfig, WorkQuantumError,
    WorkQuantumInvokeRequest, WorkQuantumRuntime,
};
use crate::work_store::{
    ApprovalPreview, DraftSave, ExecutionIntent, ExpectedCandidate, ExpectedTurn, FirstMessage,
    IntakeTurn, PinnedSandboxImage, ProcessInstanceId, QuantumEvent, QuantumEventKind,
    QuantumRunState, RoeApproval, RoeCandidate, RuntimeAttachError, RuntimeConflict,
    RuntimeMissing, SandboxReconciliation, SandboxReconciliationClaimOutcome,
    SandboxReconciliationState, ScopeDraft, StartExecution, Work, WorkId, WorkState, WorkStore,
    WorkStoreError,
};
use serde_json::{Value, json};

const HEADER: &str = "x-decepticon-work-auth";
// JSON may encode every message byte and all 128 request-ID bytes as six-byte escapes.
const MAX_BODY_BYTES: usize = 6 * 1_048_576 + 1_024;
const MAX_PAGE_SIZE: u32 = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkServiceShutdownReason {
    QuantumOwnerFailed,
}

impl std::fmt::Display for WorkServiceShutdownReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::QuantumOwnerFailed => "quantum invocation owner failed",
        })
    }
}

#[derive(Clone)]
pub struct WorkServiceShutdown {
    requested: watch::Sender<Option<WorkServiceShutdownReason>>,
}

impl WorkServiceShutdown {
    pub fn new() -> Self {
        let (requested, _) = watch::channel(None);
        Self { requested }
    }

    pub fn request(&self, reason: WorkServiceShutdownReason) {
        if self.requested.borrow().is_none() {
            self.requested.send_replace(Some(reason));
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<WorkServiceShutdownReason>> {
        self.requested.subscribe()
    }

    pub async fn requested(&self) -> WorkServiceShutdownReason {
        let mut requested = self.subscribe();
        loop {
            if let Some(reason) = *requested.borrow_and_update() {
                return reason;
            }
            if requested.changed().await.is_err() {
                panic!("work service shutdown sender dropped without a fatal reason");
            }
        }
    }
}

impl Default for WorkServiceShutdown {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
struct ServiceState {
    store: WorkStore,
    token: [u8; 64],
    intake: Option<IntakeEngine>,
    execution: WorkExecutionRuntime,
}
#[derive(Clone, Default)]
pub struct WorkExecutionRuntime {
    sandbox_image: Option<PinnedSandboxImage>,
    reconciliation_runner: Option<ReconciliationRunner>,
    runtime_registry: Option<Arc<WorkRuntimeRegistry>>,
    quantum: Option<Arc<WorkQuantumRuntime>>,
}

impl WorkExecutionRuntime {
    pub fn new(
        sandbox_image: Option<PinnedSandboxImage>,
        reconciliation_runner: Option<ReconciliationRunner>,
    ) -> Self {
        Self {
            sandbox_image,
            reconciliation_runner,
            runtime_registry: None,
            quantum: None,
        }
    }

    pub fn with_runtime_registry(mut self, registry: Arc<WorkRuntimeRegistry>) -> Self {
        self.runtime_registry = Some(registry);
        self
    }

    pub fn with_quantum_model_route(
        mut self,
        store: WorkStore,
        registry: Arc<WorkRuntimeRegistry>,
        process_id: ProcessInstanceId,
        route: crate::model_route::ResolvedModelRoute,
        shutdown: WorkServiceShutdown,
    ) -> Result<Self, String> {
        let config = WorkGraphConfig::new(route.base_url, route.key_file, route.assignments)?;
        let catalog = WorkGraphCatalog::new(config);
        let backend = LiveQuantumRuntimeBackend::new(registry, catalog);
        let invoker = QuantumInvoker::new(store.clone(), process_id, backend, shutdown.clone())
            .map_err(|error| error.to_string())?;
        let pin = SupportedWorkGraph::WorkV1
            .pin()
            .map_err(|error| error.to_string())?;
        self.quantum = Some(Arc::new(WorkQuantumRuntime::new(store, pin, invoker)));
        Ok(self)
    }

    #[cfg(test)]
    pub(crate) fn with_quantum_runtime(mut self, runtime: Arc<WorkQuantumRuntime>) -> Self {
        self.quantum = Some(runtime);
        self
    }
}

/// Aggregate dashboard metrics derived only from the works store.
/// Findings/token data live outside this store and are not invented here.
#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct MetricsView {
    pub total_works: usize,
    pub by_state: std::collections::BTreeMap<String, usize>,
    pub recent: Vec<WorkView>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkRequest {
    pub request_id: String,
    pub first_message: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct WorkView {
    pub id: String,
    pub title: String,
    pub state: String,
    pub created_at: String,
}

impl From<Work> for WorkView {
    fn from(work: Work) -> Self {
        let state = match work.state {
            WorkState::Provisioning => "provisioning",
            WorkState::Interviewing => "interviewing",
            WorkState::ApprovalPending => "approval_pending",
            WorkState::Approved => "approved",
            WorkState::NeedsAttention => "needs_attention",
        };
        Self {
            id: work.id.as_str().to_owned(),
            title: work.title,
            state: state.to_owned(),
            created_at: work.created_at,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct FirstMessageView {
    pub id: String,
    pub work_id: String,
    pub request_id: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct WorkRuntimeView {
    pub work_id: String,
    pub intent_id: String,
    pub binding_digest: String,
    pub state: String,
}

impl From<FirstMessage> for FirstMessageView {
    fn from(message: FirstMessage) -> Self {
        Self {
            id: message.id,
            work_id: message.work_id.as_str().to_owned(),
            request_id: message.client_request_id,
            content: message.content,
            created_at: message.created_at,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct IntakeTurnView {
    pub sequence: i64,
    pub id: String,
    pub work_id: String,
    pub request_id: String,
    pub user_content: String,
    pub assistant_content: Option<String>,
    pub state: String,
    pub created_at: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct IntakeStatusView {
    pub configured: bool,
}

impl From<IntakeTurn> for IntakeTurnView {
    fn from(turn: IntakeTurn) -> Self {
        Self {
            sequence: turn.sequence,
            id: turn.id,
            work_id: turn.work_id.as_str().to_owned(),
            request_id: turn.client_request_id,
            user_content: turn.user_content,
            assistant_content: turn.assistant_content,
            state: turn.state,
            created_at: turn.created_at,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkDraftView {
    pub work_id: String,
    pub content: String,
    pub request_id: Option<String>,
    pub revision: i64,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RoeCandidateView {
    pub id: String,
    pub work_id: String,
    pub version: i64,
    pub turn_id: String,
    pub turn_sequence: i64,
    pub document_base64: String,
    pub document_sha256: String,
    pub policy_sha256: String,
}

impl From<RoeCandidate> for RoeCandidateView {
    fn from(candidate: RoeCandidate) -> Self {
        Self {
            id: candidate.id,
            work_id: candidate.work_id.as_str().to_owned(),
            version: candidate.version,
            turn_id: candidate.turn_id,
            turn_sequence: candidate.turn_sequence,
            document_base64: data_encoding::BASE64.encode(&candidate.document),
            document_sha256: candidate.document_sha256,
            policy_sha256: candidate.policy_sha256,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RoeApprovalView {
    pub preview: ApprovalPreview,
    pub publication_state: String,
    pub operator_id: String,
    pub operator_action_id: String,
    pub approved_at: String,
}

impl From<RoeApproval> for RoeApprovalView {
    fn from(approval: RoeApproval) -> Self {
        Self {
            preview: approval.preview,
            publication_state: approval.publication_state,
            operator_id: approval.operator_id,
            operator_action_id: approval.operator_action_id,
            approved_at: approval.approved_at,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct ExecutionIntentView {
    pub id: String,
    pub work_id: String,
    pub client_request_id: String,
    pub candidate_id: String,
    pub candidate_version: i64,
    pub turn_id: String,
    pub turn_sequence: i64,
    pub operator_action_id: String,
    pub roe_sha256: String,
    pub policy_sha256: String,
    pub sandbox_image: String,
    pub created_at: String,
}

impl From<ExecutionIntent> for ExecutionIntentView {
    fn from(intent: ExecutionIntent) -> Self {
        Self {
            id: intent.id,
            work_id: intent.work_id.as_str().to_owned(),
            client_request_id: intent.client_request_id,
            candidate_id: intent.candidate_id,
            candidate_version: intent.candidate_version,
            turn_id: intent.turn_id,
            turn_sequence: intent.turn_sequence,
            operator_action_id: intent.operator_action_id,
            roe_sha256: intent.roe_sha256,
            policy_sha256: intent.policy_sha256,
            sandbox_image: intent.sandbox_image.as_str().to_owned(),
            created_at: intent.created_at,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct SandboxAdmissionView {
    pub work_id: String,
    pub intent_id: String,
    pub state: String,
    pub reason_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<SandboxReconciliation> for SandboxAdmissionView {
    fn from(reconciliation: SandboxReconciliation) -> Self {
        let state = match reconciliation.state {
            SandboxReconciliationState::Pending => "pending",
            SandboxReconciliationState::Reconciling => "reconciling",
            SandboxReconciliationState::Admitted => "admitted",
            SandboxReconciliationState::NeedsAttention => "needs_attention",
        };
        Self {
            work_id: reconciliation.work_id.as_str().to_owned(),
            intent_id: reconciliation.intent_id,
            state: state.into(),
            reason_code: reconciliation.reason_code,
            created_at: reconciliation.created_at,
            updated_at: reconciliation.updated_at,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRoeCandidateRequest {
    scope: ScopeDraft,
    expected_turn: ExpectedTurn,
    expected_candidate: Option<ExpectedCandidate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveRoeRequest {
    preview: ApprovalPreview,
    operator_action_id: String,
}

#[derive(Deserialize)]
struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
struct IntakePage {
    after_sequence: Option<i64>,
}

#[derive(Deserialize)]
struct QuantumEventPage {
    page_size: Option<u16>,
    after_sequence: Option<u64>,
}

#[derive(Serialize)]
struct WorkQuantumInvocationView {
    run_id: String,
    revision: u64,
    status: &'static str,
}

#[derive(Serialize)]
struct WorkQuantumEventView {
    sequence: u64,
    kind: &'static str,
    created_at: String,
    content: Value,
}

#[derive(Serialize)]
struct WorkQuantumRunView {
    run_id: String,
    revision: u64,
    status: &'static str,
    events: Vec<WorkQuantumEventView>,
    next_after: u64,
}

#[derive(Deserialize)]
struct SubmitIntakeTurnRequest {
    request_id: String,
    content: String,
}

#[derive(Serialize)]
struct ErrorView {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<i64>,
}

type ApiResult<T> = Result<T, (StatusCode, Json<ErrorView>)>;

fn error(status: StatusCode, code: &'static str) -> (StatusCode, Json<ErrorView>) {
    (
        status,
        Json(ErrorView {
            code,
            current_revision: None,
        }),
    )
}

fn store_error(error_value: WorkStoreError) -> (StatusCode, Json<ErrorView>) {
    match error_value {
        WorkStoreError::InvalidInput(_) => error(StatusCode::BAD_REQUEST, "invalid_input"),
        WorkStoreError::InvalidProposal(_) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_proposal")
        }
        WorkStoreError::RequestConflict => error(StatusCode::CONFLICT, "request_conflict"),
        WorkStoreError::AuthorizationNotLive => {
            error(StatusCode::PRECONDITION_FAILED, "authorization_not_live")
        }
        WorkStoreError::NeedsAttention | WorkStoreError::UnsafePath(_) => {
            error(StatusCode::CONFLICT, "needs_attention")
        }
        other => {
            eprintln!("work service storage error: {other}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error")
        }
    }
}

fn runtime_error(error_value: RuntimeAttachError) -> (StatusCode, Json<ErrorView>) {
    match error_value {
        RuntimeAttachError::Missing(
            RuntimeMissing::Work | RuntimeMissing::Intent | RuntimeMissing::Binding,
        ) => error(StatusCode::NOT_FOUND, "not_found"),
        RuntimeAttachError::Conflict(
            RuntimeConflict::PathIntent
            | RuntimeConflict::BindingIdentity
            | RuntimeConflict::GatewayIdentity
            | RuntimeConflict::Image
            | RuntimeConflict::Policy
            | RuntimeConflict::RuntimePhase
            | RuntimeConflict::DaemonProtocol,
        ) => error(StatusCode::CONFLICT, "needs_attention"),
        RuntimeAttachError::AuthorizationNotLive => {
            error(StatusCode::PRECONDITION_FAILED, "authorization_not_live")
        }
        RuntimeAttachError::GatewayUnavailable => {
            error(StatusCode::SERVICE_UNAVAILABLE, "gateway_unavailable")
        }
        RuntimeAttachError::AmbiguousExecOutcome => {
            error(StatusCode::SERVICE_UNAVAILABLE, "execution_outcome_unknown")
        }
        RuntimeAttachError::StorageUnavailable => {
            error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error")
        }
        RuntimeAttachError::NotConfigured => {
            error(StatusCode::SERVICE_UNAVAILABLE, "execution_not_configured")
        }
        RuntimeAttachError::NotAttached => error(StatusCode::NOT_FOUND, "runtime_not_attached"),
    }
}

fn quantum_error(error_value: WorkQuantumError) -> (StatusCode, Json<ErrorView>) {
    match error_value {
        WorkQuantumError::InvalidInput => error(StatusCode::BAD_REQUEST, "invalid_input"),
        WorkQuantumError::Authorization => {
            error(StatusCode::PRECONDITION_FAILED, "authorization_not_live")
        }
        WorkQuantumError::Conflict => error(StatusCode::CONFLICT, "needs_attention"),
        WorkQuantumError::DurableState => error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::RequestConflict,
        ) => error(StatusCode::CONFLICT, "request_conflict"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::InvalidOperation,
        ) => error(StatusCode::CONFLICT, "invalid_operation"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::StaleRevision,
        ) => error(StatusCode::CONFLICT, "stale_revision"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::ActiveRun,
        ) => error(StatusCode::CONFLICT, "active_run"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::MissingRun,
        ) => error(StatusCode::NOT_FOUND, "not_found"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::InvalidRequest,
        ) => error(StatusCode::BAD_REQUEST, "invalid_input"),
        WorkQuantumError::Invocation(
            crate::quantum_invocation::QuantumInvocationError::RuntimeAuthorization,
        ) => error(StatusCode::PRECONDITION_FAILED, "authorization_not_live"),
        WorkQuantumError::Invocation(_) => {
            error(StatusCode::SERVICE_UNAVAILABLE, "execution_unavailable")
        }
    }
}

fn parse_id(raw: &str) -> ApiResult<WorkId> {
    WorkId::from_str(raw).map_err(store_error)
}

fn found<T>(value: Option<T>) -> ApiResult<T> {
    value.ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found"))
}

async fn authorize(
    State(state): State<Arc<ServiceState>>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let authorized = headers.get(HEADER).is_some_and(|value| {
        let bytes = value.as_bytes();
        bytes.len() == state.token.len() && bytes.ct_eq(&state.token).unwrap_u8() == 1
    });
    if !authorized {
        return error(StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large").into_response(),
    };
    next.run(axum::extract::Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn create(
    State(state): State<Arc<ServiceState>>,
    Json(body): Json<CreateWorkRequest>,
) -> ApiResult<(StatusCode, Json<WorkView>)> {
    let work = state
        .store
        .create_from_first_message(&body.request_id, &body.first_message)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::OK, Json(work.into())))
}

async fn list(
    State(state): State<Arc<ServiceState>>,
    Query(page): Query<Page>,
) -> ApiResult<Json<Vec<WorkView>>> {
    let limit = page.limit.unwrap_or(MAX_PAGE_SIZE);
    if limit == 0 || limit > MAX_PAGE_SIZE {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_page"));
    }
    let works = state
        .store
        .list_page(page.offset.unwrap_or(0), limit)
        .await
        .map_err(store_error)?;
    Ok(Json(works.into_iter().map(Into::into).collect()))
}

async fn metrics(State(state): State<Arc<ServiceState>>) -> ApiResult<Json<MetricsView>> {
    let works = state.store.list().await.map_err(store_error)?;
    let mut by_state = std::collections::BTreeMap::new();
    for work in &works {
        *by_state
            .entry(WorkView::from(work.clone()).state)
            .or_default() += 1;
    }
    Ok(Json(MetricsView {
        total_works: works.len(),
        by_state,
        recent: works.into_iter().take(10).map(Into::into).collect(),
    }))
}

async fn get_work(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkView>> {
    Ok(Json(
        found(
            state
                .store
                .get(&parse_id(&id)?)
                .await
                .map_err(store_error)?,
        )?
        .into(),
    ))
}

async fn first_message(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<FirstMessageView>> {
    Ok(Json(
        found(
            state
                .store
                .first_message(&parse_id(&id)?)
                .await
                .map_err(store_error)?,
        )?
        .into(),
    ))
}

async fn draft(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkDraftView>> {
    let draft = found(
        state
            .store
            .draft(&parse_id(&id)?)
            .await
            .map_err(store_error)?,
    )?;
    Ok(Json(WorkDraftView {
        work_id: id,
        content: draft.content,
        request_id: draft.request_id,
        revision: draft.revision,
    }))
}

async fn save_draft(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<WorkDraftView>,
) -> ApiResult<Json<WorkDraftView>> {
    let work_id = parse_id(&id)?;
    if body.work_id != id {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_input"));
    }
    match state
        .store
        .save_draft(
            &work_id,
            &body.content,
            body.request_id.as_deref(),
            body.revision,
        )
        .await
        .map_err(store_error)?
    {
        DraftSave::Saved(revision) => Ok(Json(WorkDraftView { revision, ..body })),
        DraftSave::Missing => Err(error(StatusCode::NOT_FOUND, "not_found")),
        DraftSave::Conflict(current_revision) => Err((
            StatusCode::CONFLICT,
            Json(ErrorView {
                code: "draft_conflict",
                current_revision: Some(current_revision),
            }),
        )),
    }
}

async fn submit_intake_turn(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<SubmitIntakeTurnRequest>,
) -> ApiResult<Json<IntakeTurnView>> {
    let work_id = parse_id(&id)?;
    let turn = found(
        state
            .store
            .submit_intake_turn(&work_id, &body.request_id, &body.content)
            .await
            .map_err(store_error)?,
    )?;
    if let Some(intake) = &state.intake {
        intake.dispatch(work_id);
    }
    Ok(Json(turn.into()))
}

async fn intake_timeline(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Query(page): Query<IntakePage>,
) -> ApiResult<Json<Vec<IntakeTurnView>>> {
    Ok(Json(
        found(
            state
                .store
                .intake_timeline(&parse_id(&id)?, page.after_sequence.unwrap_or(0), 1)
                .await
                .map_err(store_error)?,
        )?
        .into_iter()
        .map(Into::into)
        .collect(),
    ))
}

async fn intake_status(State(state): State<Arc<ServiceState>>) -> Json<IntakeStatusView> {
    Json(IntakeStatusView {
        configured: state.intake.as_ref().is_some_and(IntakeEngine::configured),
    })
}

async fn provision(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkView>> {
    let work_id = parse_id(&id)?;
    let work = found(state.store.provision(&work_id).await.map_err(store_error)?)?;
    if work.state == WorkState::Interviewing
        && let Some(intake) = &state.intake
    {
        intake.dispatch(work_id);
    }
    Ok(Json(work.into()))
}

async fn create_roe_candidate(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<CreateRoeCandidateRequest>,
) -> ApiResult<(StatusCode, Json<RoeCandidateView>)> {
    let candidate = state
        .store
        .propose_roe_draft(
            &parse_id(&id)?,
            &body.scope,
            &body.expected_turn,
            body.expected_candidate.as_ref(),
        )
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(candidate.into())))
}

async fn latest_roe_candidate(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<RoeCandidateView>> {
    Ok(Json(
        found(
            state
                .store
                .latest_roe_candidate(&parse_id(&id)?)
                .await
                .map_err(store_error)?,
        )?
        .into(),
    ))
}

async fn approve_roe(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<ApproveRoeRequest>,
) -> ApiResult<Json<RoeApprovalView>> {
    Ok(Json(
        state
            .store
            .approve_roe(&parse_id(&id)?, &body.preview, &body.operator_action_id)
            .await
            .map_err(store_error)?
            .into(),
    ))
}

async fn roe_approval(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<RoeApprovalView>> {
    Ok(Json(
        found(
            state
                .store
                .roe_approval(&parse_id(&id)?)
                .await
                .map_err(store_error)?,
        )?
        .into(),
    ))
}

async fn create_execution_intent(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    body: Result<Json<StartExecution>, JsonRejection>,
) -> ApiResult<Json<ExecutionIntentView>> {
    let Json(body) = body.map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_input"))?;
    let work_id = parse_id(&id)?;
    found(state.store.get(&work_id).await.map_err(store_error)?)?;
    let sandbox_image = state
        .execution
        .sandbox_image
        .as_ref()
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "execution_not_configured"))?;
    Ok(Json(
        state
            .store
            .claim_execution_intent(&work_id, &body, sandbox_image)
            .await
            .map_err(store_error)?
            .into(),
    ))
}

async fn current_execution_intent(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ExecutionIntentView>> {
    Ok(Json(
        found(
            state
                .store
                .execution_intent(&parse_id(&id)?)
                .await
                .map_err(store_error)?,
        )?
        .into(),
    ))
}

async fn exact_reconciliation(
    state: &ServiceState,
    work: &str,
    intent: &str,
) -> ApiResult<SandboxReconciliation> {
    let work_id = parse_id(work)?;
    found(state.store.get(&work_id).await.map_err(store_error)?)?;
    let current_intent = found(
        state
            .store
            .execution_intent(&work_id)
            .await
            .map_err(store_error)?,
    )?;
    if current_intent.id != intent {
        return Err(error(StatusCode::CONFLICT, "request_conflict"));
    }
    let reconciliation = found(
        state
            .store
            .sandbox_reconciliation(&work_id)
            .await
            .map_err(store_error)?,
    )?;
    if reconciliation.intent_id != intent {
        return Err(error(StatusCode::CONFLICT, "request_conflict"));
    }
    Ok(reconciliation)
}

async fn execution_admission(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    if !body.is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_input"));
    }
    let reconciliation = exact_reconciliation(&state, &work, &intent).await?;
    match reconciliation.state {
        SandboxReconciliationState::Admitted => {
            return Ok((
                StatusCode::OK,
                Json(SandboxAdmissionView::from(reconciliation)),
            )
                .into_response());
        }
        SandboxReconciliationState::NeedsAttention => {
            return Ok((
                StatusCode::CONFLICT,
                Json(SandboxAdmissionView::from(reconciliation)),
            )
                .into_response());
        }
        SandboxReconciliationState::Pending | SandboxReconciliationState::Reconciling => {}
    }
    let runner = state
        .execution
        .reconciliation_runner
        .as_ref()
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "execution_not_configured"))?;
    let work_id = parse_id(&work)?;
    let claim = match state
        .store
        .claim_sandbox_reconciliation(&work_id)
        .await
        .map_err(store_error)?
    {
        SandboxReconciliationClaimOutcome::Admitted(_) => {
            let current = exact_reconciliation(&state, &work, &intent).await?;
            return Ok((StatusCode::OK, Json(SandboxAdmissionView::from(current))).into_response());
        }
        SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
    };
    if claim.intent.id != intent {
        return Err(error(StatusCode::CONFLICT, "request_conflict"));
    }
    let outcome = match runner(state.store.clone(), claim).await {
        Ok(outcome) => outcome,
        Err(WorkStoreError::NeedsAttention) => {
            let current = exact_reconciliation(&state, &work, &intent).await?;
            return Ok((
                StatusCode::CONFLICT,
                Json(SandboxAdmissionView::from(current)),
            )
                .into_response());
        }
        Err(other) => return Err(store_error(other)),
    };
    match outcome {
        ReconcileOutcome::Bound(_) => {
            let current = exact_reconciliation(&state, &work, &intent).await?;
            Ok((StatusCode::OK, Json(SandboxAdmissionView::from(current))).into_response())
        }
        ReconcileOutcome::Retryable(reason) if reason.is_progress() => {
            let current = exact_reconciliation(&state, &work, &intent).await?;
            Ok((
                StatusCode::ACCEPTED,
                Json(SandboxAdmissionView::from(current)),
            )
                .into_response())
        }
        ReconcileOutcome::Retryable(_) => Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
        )),
    }
}

async fn current_execution_admission(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
) -> ApiResult<Json<SandboxAdmissionView>> {
    Ok(Json(
        exact_reconciliation(&state, &work, &intent).await?.into(),
    ))
}

fn runtime_view(
    binding: &crate::sandbox::work_runtime::WorkRuntimeBinding,
    state: &str,
) -> WorkRuntimeView {
    WorkRuntimeView {
        work_id: binding.key().work_id.as_str().to_owned(),
        intent_id: binding.key().intent_id.clone(),
        binding_digest: binding.key().binding_digest.clone(),
        state: state.to_owned(),
    }
}

async fn attach_execution_runtime(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<WorkRuntimeView>> {
    if !body.is_empty() {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_input"));
    }
    let registry = state
        .execution
        .runtime_registry
        .as_ref()
        .ok_or_else(|| runtime_error(RuntimeAttachError::NotConfigured))?;
    let binding = registry
        .attach(&parse_id(&work)?, &intent)
        .await
        .map_err(runtime_error)?;
    Ok(Json(runtime_view(&binding, "ready")))
}

async fn current_execution_runtime(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
) -> ApiResult<Json<WorkRuntimeView>> {
    let registry = state
        .execution
        .runtime_registry
        .as_ref()
        .ok_or_else(|| runtime_error(RuntimeAttachError::NotAttached))?;
    let binding = registry
        .attached(&parse_id(&work)?, &intent)
        .await
        .map_err(runtime_error)?;
    Ok(Json(runtime_view(&binding, "attached")))
}

fn invocation_status(status: QuantumInvocationStatus) -> &'static str {
    match status {
        QuantumInvocationStatus::Preparing => "preparing",
        QuantumInvocationStatus::Running { .. } => "running",
        QuantumInvocationStatus::Cancelling => "cancelling",
        QuantumInvocationStatus::Completed => "completed",
        QuantumInvocationStatus::Paused => "paused",
        QuantumInvocationStatus::Failed { .. } => "failed",
        QuantumInvocationStatus::Cancelled => "cancelled",
        QuantumInvocationStatus::OutcomeUnknown { .. } => "outcome_unknown",
    }
}

fn durable_run_status(status: QuantumRunState) -> &'static str {
    match status {
        QuantumRunState::Ready => "ready",
        QuantumRunState::Claimed => "claimed",
        QuantumRunState::Running => "running",
        QuantumRunState::Retryable => "retryable",
        QuantumRunState::Paused => "paused",
        QuantumRunState::CancelRequested => "cancel_requested",
        QuantumRunState::Completed => "completed",
        QuantumRunState::Failed => "failed",
        QuantumRunState::Cancelled => "cancelled",
        QuantumRunState::OutcomeUnknown => "outcome_unknown",
    }
}

fn execution_content(event: &QuantumEvent) -> Value {
    match event.kind {
        QuantumEventKind::Observation => observation_content(&event.payload),
        QuantumEventKind::EventBudgetExhausted => json!({"type": "budget", "exhausted": true}),
        kind => json!({"type": "status", "status": redacted_event_kind(kind)}),
    }
}

fn interrupted_content(body: &Value) -> Value {
    let questions = body.get("questions").cloned().unwrap_or_else(|| json!([]));
    if questions.as_array().is_some_and(|items| !items.is_empty()) {
        return json!({
            "type": "ask_user_question",
            "count": body.get("count").and_then(Value::as_u64).unwrap_or(0),
            "questions": questions,
        });
    }
    let pause_code = body
        .get("pause_code")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let pause_detail = body
        .get("pause_detail")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    if pause_code.is_some() || pause_detail.is_some() {
        json!({
            "type": "status",
            "status": "paused",
            "kind": "decepticon.time_window",
            "code": pause_code,
            "detail": pause_detail,
        })
    } else {
        json!({
            "type": "status",
            "status": "interrupted",
            "count": body.get("count").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}

fn observation_content(payload: &Value) -> Value {
    let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
    let body = payload.get("body").cloned().unwrap_or(Value::Null);
    match kind {
        "assistant_text" => json!({
            "type": "ai_message",
            "content": body.get("text").and_then(Value::as_str).unwrap_or(""),
            "truncated": body.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        }),
        "tool_lifecycle" => {
            let tool_name = body.get("tool_name").and_then(Value::as_str);
            let bash = matches!(tool_name, Some("execute" | "bash" | "bash_output"));
            json!({
                "type": if bash { "bash_result" } else { "tool_result" },
                "tool_name": tool_name,
                "phase": body.get("phase").and_then(Value::as_str).unwrap_or(""),
                "content": body.get("text").and_then(Value::as_str).unwrap_or(""),
                "truncated": body.get("truncated").and_then(Value::as_bool).unwrap_or(false),
            })
        }
        "interrupted" => interrupted_content(&body),
        "subagent" => json!({
            "type": body.get("event").and_then(Value::as_str).unwrap_or("subagent"),
            "agent": body.get("agent").and_then(Value::as_str).unwrap_or(""),
            "content": body.get("text").and_then(Value::as_str).unwrap_or(""),
            "tool_name": body.get("tool_name").cloned().unwrap_or(Value::Null),
            "tool_args": body.get("tool_args").and_then(Value::as_str).unwrap_or(""),
            "status": body.get("status").cloned().unwrap_or(Value::Null),
            "truncated": body.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        }),
        "budget" => json!({
            "type": "budget",
            "kind": body.get("type").and_then(Value::as_str).unwrap_or("budget_usage"),
            "spent_usd": body.get("spent_usd").cloned().unwrap_or(Value::Null),
            "cap_usd": body.get("cap_usd").cloned().unwrap_or(Value::Null),
            "used_pct": body.get("used_pct").cloned().unwrap_or(Value::Null),
        }),
        "graph_stopped" => json!({
            "type": "status",
            "status": body.get("outcome").and_then(Value::as_str).unwrap_or("stopped"),
        }),
        _ => json!({"type": "status", "status": "observation"}),
    }
}

fn redacted_event_kind(kind: QuantumEventKind) -> &'static str {
    match kind {
        QuantumEventKind::AttemptClaimed => "attempt_claimed",
        QuantumEventKind::AttemptDispatched => "attempt_dispatched",
        QuantumEventKind::FailedBeforeDispatch => "failed_before_dispatch",
        QuantumEventKind::AttemptCompleted => "attempt_completed",
        QuantumEventKind::AttemptFailed => "attempt_failed",
        QuantumEventKind::AttemptPaused => "attempt_paused",
        QuantumEventKind::CancelRequested => "cancel_requested",
        QuantumEventKind::AttemptCancelled => "attempt_cancelled",
        QuantumEventKind::OutcomeUnknown => "outcome_unknown",
        QuantumEventKind::Observation => "observation",
        QuantumEventKind::EventBudgetExhausted => "event_budget_exhausted",
    }
}

async fn invoke_quantum(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
    body: Result<Json<WorkQuantumInvokeRequest>, JsonRejection>,
) -> ApiResult<Json<WorkQuantumInvocationView>> {
    let Json(body) = body.map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_input"))?;
    let work_id = parse_id(&work)?;
    let runtime = state
        .execution
        .quantum
        .as_ref()
        .ok_or_else(|| error(StatusCode::SERVICE_UNAVAILABLE, "execution_not_configured"))?;
    let (request_id, operation) = body.into_parts().map_err(quantum_error)?;
    let invocation = runtime
        .invoke(&work_id, &intent, request_id, operation)
        .await
        .map_err(quantum_error)?;
    let run = state
        .store
        .quantum_run(invocation.run_id())
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?
        .ok_or_else(|| error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?;
    Ok(Json(WorkQuantumInvocationView {
        run_id: run.id.to_string(),
        revision: run.revision,
        status: invocation_status(invocation.status()),
    }))
}

async fn quantum_run_readback(
    State(state): State<Arc<ServiceState>>,
    Path((work, intent)): Path<(String, String)>,
    Query(page): Query<QuantumEventPage>,
) -> ApiResult<Json<WorkQuantumRunView>> {
    let work_id = parse_id(&work)?;
    let run = state
        .store
        .quantum_run_for_work(&work_id)
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found"))?;
    if run.intent_id != intent {
        return Err(error(StatusCode::NOT_FOUND, "not_found"));
    }
    let page_size = page.page_size.unwrap_or(100);
    let page_size = std::num::NonZeroU16::new(page_size)
        .filter(|limit| limit.get() <= 100)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_input"))?;
    let events = state
        .store
        .quantum_run_events(&run.id, page.after_sequence.unwrap_or(0), page_size)
        .await
        .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error"))?;
    Ok(Json(WorkQuantumRunView {
        run_id: run.id.to_string(),
        revision: run.revision,
        status: durable_run_status(run.state),
        events: events
            .events
            .into_iter()
            .map(|event| WorkQuantumEventView {
                sequence: event.sequence,
                kind: redacted_event_kind(event.kind),
                created_at: event.created_at.clone(),
                content: execution_content(&event),
            })
            .collect(),
        next_after: events.next_after,
    }))
}

/// Caller supplies a 32-byte secret over a host-only channel; only its lowercase
/// hex representation is accepted on requests. The secret is never logged.
pub fn router(store: WorkStore, secret: [u8; 32]) -> Router {
    authenticated_router(store, secret, None, WorkExecutionRuntime::default())
}

pub fn router_with_execution_image(
    store: WorkStore,
    secret: [u8; 32],
    sandbox_image: PinnedSandboxImage,
) -> Router {
    authenticated_router(
        store,
        secret,
        None,
        WorkExecutionRuntime::new(Some(sandbox_image), None),
    )
}

pub fn router_with_execution_runtime(
    store: WorkStore,
    secret: [u8; 32],
    execution: WorkExecutionRuntime,
) -> Router {
    authenticated_router(store, secret, None, execution)
}

fn authenticated_router(
    store: WorkStore,
    secret: [u8; 32],
    intake: Option<IntakeEngine>,
    execution: WorkExecutionRuntime,
) -> Router {
    let (routes, state) = routes(store, secret, intake, execution);
    routes
        .layer(from_fn_with_state(state.clone(), authorize))
        .layer(from_fn(browser_origin))
        .with_state(state)
}

/// The browser dashboard (clients/web) calls this server cross-origin from a
/// loopback dev/Docker port, so custom auth headers trigger a preflight that
/// must bypass auth. Only loopback http origins are echoed; other origins
/// (including non-browser clients) get no CORS headers and keep prior behavior.
fn is_loopback_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host == "[::1]" || host.starts_with("[::1]:") {
        return true;
    }
    let host = match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    };
    matches!(host, "127.0.0.1" | "localhost")
}

async fn browser_origin(request: axum::extract::Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let allowed = origin.as_deref().is_some_and(is_loopback_origin);
    if request.method() == axum::http::Method::OPTIONS && allowed {
        let mut response = Response::new(Body::empty());
        let headers = response.headers_mut();
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            origin.unwrap().parse().expect("validated origin header"),
        );
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, PUT, OPTIONS".parse().expect("static header"),
        );
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            "content-type, x-decepticon-work-auth"
                .parse()
                .expect("static header"),
        );
        headers.insert(
            axum::http::header::VARY,
            "Origin".parse().expect("static header"),
        );
        *response.status_mut() = StatusCode::NO_CONTENT;
        return response;
    }
    let mut response = next.run(request).await;
    if allowed {
        let headers = response.headers_mut();
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            origin.unwrap().parse().expect("validated origin header"),
        );
        headers.insert(
            axum::http::header::VARY,
            "Origin".parse().expect("static header"),
        );
    }
    response
}

pub fn router_with_intake(store: WorkStore, secret: [u8; 32], intake: IntakeEngine) -> Router {
    authenticated_router(store, secret, Some(intake), WorkExecutionRuntime::default())
}

pub fn router_with_intake_and_execution_runtime(
    store: WorkStore,
    secret: [u8; 32],
    intake: IntakeEngine,
    execution: WorkExecutionRuntime,
) -> Router {
    authenticated_router(store, secret, Some(intake), execution)
}

pub(crate) fn local_router(
    store: WorkStore,
    intake: Option<IntakeEngine>,
    execution: WorkExecutionRuntime,
) -> Router {
    let (routes, state) = routes(store, [0; 32], intake, execution);
    routes.with_state(state)
}

fn routes(
    store: WorkStore,
    secret: [u8; 32],
    intake: Option<IntakeEngine>,
    execution: WorkExecutionRuntime,
) -> (Router<Arc<ServiceState>>, Arc<ServiceState>) {
    let mut token = [0; 64];
    data_encoding::HEXLOWER.encode_mut(&secret, &mut token);
    let state = Arc::new(ServiceState {
        store,
        token,
        intake,
        execution,
    });
    let routes = Router::new()
        .route("/v1/intake-status", get(intake_status))
        .route("/v1/metrics", get(metrics))
        .route("/v1/works", post(create).get(list))
        .route("/v1/works/{id}", get(get_work))
        .route("/v1/works/{id}/first-message", get(first_message))
        .route("/v1/works/{id}/draft", get(draft).put(save_draft))
        .route(
            "/v1/works/{id}/intake-turns",
            post(submit_intake_turn).get(intake_timeline),
        )
        .route("/v1/works/{id}/provision", post(provision))
        .route("/v1/works/{id}/roe-candidates", post(create_roe_candidate))
        .route(
            "/v1/works/{id}/roe-candidates/latest",
            get(latest_roe_candidate),
        )
        .route(
            "/v1/works/{id}/roe-approval",
            post(approve_roe).get(roe_approval),
        )
        .route(
            "/v1/works/{id}/execution-intents",
            post(create_execution_intent),
        )
        .route(
            "/v1/works/{id}/execution-intents/current",
            get(current_execution_intent),
        )
        .route(
            "/v1/works/{work}/execution-intents/{intent}/admission",
            post(execution_admission).get(current_execution_admission),
        )
        .route(
            "/v1/works/{work}/execution-intents/{intent}/runtime",
            post(attach_execution_runtime).get(current_execution_runtime),
        )
        .route(
            "/v1/works/{work}/execution-intents/{intent}/quantum-invocations",
            post(invoke_quantum),
        )
        .route(
            "/v1/works/{work}/execution-intents/{intent}/quantum-run",
            get(quantum_run_readback),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    (routes, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_observations_keep_question_and_time_window_kinds() {
        let question = observation_content(&json!({
            "kind": "interrupted",
            "body": {
                "count": 1,
                "questions": [{
                    "id": "ask-1",
                    "question": "Choose the engagement mode",
                    "header": "Mode",
                    "options": [{"label": "Internal", "description": "Internal only"}],
                    "multi_select": false,
                    "allow_other": true
                }]
            }
        }));
        assert_eq!(question["type"], "ask_user_question");
        assert_eq!(question["questions"][0]["header"], "Mode");
        assert_eq!(question["questions"][0]["options"][0]["label"], "Internal");

        let pause = observation_content(&json!({
            "kind": "interrupted",
            "body": {
                "count": 1,
                "questions": [],
                "pause_code": "BLACKOUT_WINDOW",
                "pause_detail": "falls inside blackout window"
            }
        }));
        assert_eq!(pause["type"], "status");
        assert_eq!(pause["kind"], "decepticon.time_window");
        assert_eq!(pause["code"], "BLACKOUT_WINDOW");
        assert_ne!(pause["type"], "ask_user_question");

        let empty = observation_content(&json!({
            "kind": "interrupted",
            "body": {"count": 1, "questions": []}
        }));
        assert_eq!(empty["type"], "status");
        assert_eq!(empty["status"], "interrupted");

        let subagent = observation_content(&json!({
            "kind": "subagent",
            "body": {
                "event": "subagent_message",
                "agent": "recon",
                "text": "Recon specialist reply",
                "tool_name": null,
                "tool_args": null,
                "status": null,
                "truncated": false
            }
        }));
        assert_eq!(subagent["type"], "subagent_message");
        assert_eq!(subagent["content"], "Recon specialist reply");
    }

    #[test]
    fn runtime_errors_have_a_complete_bounded_http_mapping() {
        let cases = [
            (
                RuntimeAttachError::Missing(RuntimeMissing::Work),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                RuntimeAttachError::Missing(RuntimeMissing::Intent),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                RuntimeAttachError::Missing(RuntimeMissing::Binding),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::PathIntent),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::BindingIdentity),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::GatewayIdentity),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::Image),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::Policy),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::RuntimePhase),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol),
                StatusCode::CONFLICT,
                "needs_attention",
            ),
            (
                RuntimeAttachError::AuthorizationNotLive,
                StatusCode::PRECONDITION_FAILED,
                "authorization_not_live",
            ),
            (
                RuntimeAttachError::GatewayUnavailable,
                StatusCode::SERVICE_UNAVAILABLE,
                "gateway_unavailable",
            ),
            (
                RuntimeAttachError::AmbiguousExecOutcome,
                StatusCode::SERVICE_UNAVAILABLE,
                "execution_outcome_unknown",
            ),
            (
                RuntimeAttachError::StorageUnavailable,
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
            ),
            (
                RuntimeAttachError::NotConfigured,
                StatusCode::SERVICE_UNAVAILABLE,
                "execution_not_configured",
            ),
            (
                RuntimeAttachError::NotAttached,
                StatusCode::NOT_FOUND,
                "runtime_not_attached",
            ),
        ];

        for (input, expected_status, expected_code) in cases {
            let (status, Json(body)) = runtime_error(input);
            assert_eq!(status, expected_status);
            assert_eq!(body.code, expected_code);
            assert_eq!(body.current_revision, None);
        }
    }
}
