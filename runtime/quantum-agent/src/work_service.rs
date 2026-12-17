//! Private loopback work protocol. No agent or sandbox execution is reachable here.

use std::{str::FromStr, sync::Arc};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::work_intake::IntakeEngine;
use crate::work_store::{
    ExecutionIntent, ExpectedCandidate, ExpectedTurn, FirstMessage, IntakeTurn, RoeApproval,
    RoeCandidate, ScopeDraft, Work, WorkId, WorkState, WorkStore, WorkStoreError,
};

const HEADER: &str = "x-decepticon-work-auth";
// JSON may encode every message byte and all 128 request-ID bytes as six-byte escapes.
const MAX_BODY_BYTES: usize = 6 * 1_048_576 + 1_024;
const MAX_PAGE_SIZE: u32 = 100;

#[derive(Clone)]
struct ServiceState {
    store: WorkStore,
    token: [u8; 64],
    intake: Option<IntakeEngine>,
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
struct SubmitIntakeTurnRequest {
    request_id: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeRoeRequest {
    draft: ScopeDraft,
    expected_turn: ExpectedTurn,
    expected_candidate: Option<ExpectedCandidate>,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RoeCandidateView {
    pub id: String,
    pub work_id: String,
    pub version: i64,
    pub context_turn_sequence: i64,
    pub source_turn_id: Option<String>,
    pub source_workflow_revision: Option<String>,
    pub document_base64: String,
    pub sha256: String,
    pub policy_sha256: String,
}

impl From<RoeCandidate> for RoeCandidateView {
    fn from(candidate: RoeCandidate) -> Self {
        Self {
            id: candidate.id,
            work_id: candidate.work_id.as_str().to_owned(),
            version: candidate.version,
            context_turn_sequence: candidate.context_turn_sequence,
            source_turn_id: candidate.source_turn_id,
            source_workflow_revision: candidate.source_workflow_revision,
            document_base64: base64::engine::general_purpose::STANDARD.encode(candidate.document),
            sha256: candidate.sha256,
            policy_sha256: candidate.policy_sha256,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveRoeRequest {
    candidate_id: String,
    displayed_sha: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimExecutionIntentRequest {
    request_id: String,
    expected_candidate_id: String,
    expected_roe_sha256: String,
    expected_operator_action_id: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RoeApprovalView {
    pub candidate_id: String,
    pub sha256: String,
    pub policy_sha256: String,
    pub publication_state: String,
    pub context_turn_sequence: i64,
    pub operator_action_id: String,
}

impl From<RoeApproval> for RoeApprovalView {
    fn from(approval: RoeApproval) -> Self {
        Self {
            candidate_id: approval.candidate_id,
            sha256: approval.sha256,
            policy_sha256: approval.policy_sha256,
            publication_state: approval.publication_state,
            context_turn_sequence: approval.context_turn_sequence,
            operator_action_id: approval.operator_action_id,
        }
    }
}

#[derive(Serialize)]
struct ErrorView {
    code: &'static str,
}

type ApiResult<T> = Result<T, (StatusCode, Json<ErrorView>)>;

fn error(status: StatusCode, code: &'static str) -> (StatusCode, Json<ErrorView>) {
    (status, Json(ErrorView { code }))
}

fn store_error(error_value: WorkStoreError) -> (StatusCode, Json<ErrorView>) {
    match error_value {
        WorkStoreError::InvalidInput(_) => error(StatusCode::BAD_REQUEST, "invalid_input"),
        WorkStoreError::InvalidProposal(_) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_proposal")
        }
        WorkStoreError::RequestConflict => error(StatusCode::CONFLICT, "request_conflict"),
        WorkStoreError::NeedsAttention | WorkStoreError::UnsafePath(_) => {
            error(StatusCode::CONFLICT, "needs_attention")
        }
        other => {
            eprintln!("work service storage error: {other}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error")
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

async fn propose_roe(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<ProposeRoeRequest>,
) -> ApiResult<Json<RoeCandidateView>> {
    let candidate = state
        .store
        .propose_roe_draft_checked(
            &parse_id(&id)?,
            &body.draft,
            &body.expected_turn,
            body.expected_candidate.as_ref(),
        )
        .await
        .map_err(store_error)?;
    Ok(Json(candidate.into()))
}

async fn latest_roe(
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
            .approve_roe(&parse_id(&id)?, &body.candidate_id, &body.displayed_sha)
            .await
            .map_err(store_error)?
            .into(),
    ))
}

async fn get_roe_approval(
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

async fn claim_execution_intent(
    State(state): State<Arc<ServiceState>>,
    Path(id): Path<String>,
    Json(body): Json<ClaimExecutionIntentRequest>,
) -> ApiResult<Json<ExecutionIntent>> {
    Ok(Json(
        state
            .store
            .claim_execution_intent_at(
                &parse_id(&id)?,
                &body.request_id,
                &body.expected_candidate_id,
                &body.expected_roe_sha256,
                &body.expected_operator_action_id,
                chrono::Utc::now(),
            )
            .await
            .map_err(store_error)?,
    ))
}

/// Caller supplies a 32-byte secret over a host-only channel; only its lowercase
/// hex representation is accepted on requests. The secret is never logged.
pub fn router(store: WorkStore, secret: [u8; 32]) -> Router {
    router_with_optional_intake(store, secret, None)
}

pub fn router_with_intake(store: WorkStore, secret: [u8; 32], intake: IntakeEngine) -> Router {
    router_with_optional_intake(store, secret, Some(intake))
}

fn router_with_optional_intake(
    store: WorkStore,
    secret: [u8; 32],
    intake: Option<IntakeEngine>,
) -> Router {
    let mut token = [0; 64];
    data_encoding::HEXLOWER.encode_mut(&secret, &mut token);
    let state = Arc::new(ServiceState {
        store,
        token,
        intake,
    });
    Router::new()
        .route("/v1/works", post(create).get(list))
        .route("/v1/works/{id}", get(get_work))
        .route("/v1/works/{id}/first-message", get(first_message))
        .route(
            "/v1/works/{id}/intake-turns",
            post(submit_intake_turn).get(intake_timeline),
        )
        .route("/v1/works/{id}/provision", post(provision))
        .route("/v1/works/{id}/roe-candidates", post(propose_roe))
        .route("/v1/works/{id}/roe-candidates/latest", get(latest_roe))
        .route(
            "/v1/works/{id}/roe-approval",
            post(approve_roe).get(get_roe_approval),
        )
        .route(
            "/v1/works/{id}/execution-intents",
            post(claim_execution_intent),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}
