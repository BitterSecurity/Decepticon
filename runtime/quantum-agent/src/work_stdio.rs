//! Bounded, child-owned pipe protocol for the native desktop work host.

use std::str::FromStr;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    work_intake::IntakeEngine,
    work_service::{FirstMessageView, IntakeTurnView, WorkView, stdio_store_error},
    work_start::{StartCoordinator, StartStatus},
    work_store::{
        RoeApproval, RoeCandidate, ScopeDraft, WorkId, WorkRunEventData, WorkStore, WorkStoreError,
    },
};

// One 1 MiB message can expand sixfold through JSON escapes; leave room for metadata.
pub const MAX_FRAME_BYTES: usize = 8 * 1_048_576;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Create {
        request_id: String,
        first_message: String,
    },
    List {
        offset: u32,
        limit: u32,
    },
    Get {
        id: String,
    },
    FirstMessage {
        id: String,
    },
    Provision {
        id: String,
    },
    IntakeSend {
        id: String,
        request_id: String,
        text: String,
    },
    Timeline {
        id: String,
        after_sequence: i64,
        limit: u32,
    },
    RoePropose {
        id: String,
        draft: ScopeDraft,
    },
    RoeLatest {
        id: String,
    },
    RoeApprove {
        id: String,
        candidate_id: String,
        displayed_sha: String,
    },
    RoeApproval {
        id: String,
    },
    RunObserve {
        id: String,
        after_sequence: i64,
        limit: u32,
        #[serde(default)]
        intent_id: Option<String>,
    },
    RunHistory {
        id: String,
        before_sequence: Option<i64>,
        limit: u32,
    },
    FindingDetail {
        id: String,
        event_sequence: i64,
    },
    EvidenceDetail {
        id: String,
        event_sequence: i64,
    },
    BrowserFrameDetail {
        id: String,
        event_sequence: i64,
    },
    InstrumentGet {
        id: String,
    },
    InstrumentSet {
        id: String,
        request_id: String,
        expected_revision: i64,
        browser_enabled: bool,
    },
    RunStart {
        id: String,
        request_id: String,
        candidate_id: String,
        displayed_sha: String,
        selection_revision: i64,
    },
    RunStartStatus {
        id: String,
        request_id: String,
    },
}

#[derive(Serialize)]
struct RunSnapshotView {
    intent_id: String,
    client_request_id: String,
    generation: Option<String>,
    state: String,
}

#[derive(Serialize)]
struct RunEventView {
    sequence: i64,
    data: WorkRunEventData,
    created_at: String,
}

#[derive(Serialize)]
struct RunObservationView {
    run: Option<RunSnapshotView>,
    events: Vec<RunEventView>,
}

#[derive(Serialize)]
struct FindingDetailView {
    detail: Option<crate::work_store::FindingDetail>,
}

#[derive(Serialize)]
struct EvidenceDetailView {
    detail: Option<crate::work_store::EvidenceDetail>,
}

#[derive(Serialize)]
struct BrowserFrameDetailView {
    detail: Option<crate::work_store::BrowserFrameDetail>,
}

#[derive(Serialize)]
struct RoeApprovalView {
    candidate_id: String,
    sha256: String,
    policy_sha256: String,
    publication_state: String,
}

#[derive(Serialize)]
struct RoeApprovalStatusView {
    approval: Option<RoeApprovalView>,
}

impl From<RoeApproval> for RoeApprovalView {
    fn from(value: RoeApproval) -> Self {
        Self {
            candidate_id: value.candidate_id,
            sha256: value.sha256,
            policy_sha256: value.policy_sha256,
            publication_state: value.publication_state,
        }
    }
}

#[derive(Serialize)]
struct RoeCandidateView {
    id: String,
    work_id: String,
    version: i64,
    document_text: String,
    sha256: String,
    policy_sha256: String,
    source_turn_id: Option<String>,
    source_workflow_revision: Option<String>,
    context_turn_sequence: Option<i64>,
}

#[derive(Serialize)]
struct RoeLatestView {
    candidate: Option<RoeCandidateView>,
}

fn roe_view(value: RoeCandidate) -> Result<RoeCandidateView, Reply> {
    let document_text = String::from_utf8(value.document).map_err(|_| error("needs_attention"))?;
    Ok(RoeCandidateView {
        id: value.id,
        work_id: value.work_id.as_str().to_owned(),
        version: value.version,
        document_text,
        sha256: value.sha256,
        policy_sha256: value.policy_sha256,
        source_turn_id: value.source_turn_id,
        source_workflow_revision: value.source_workflow_revision,
        context_turn_sequence: value.context_turn_sequence,
    })
}

#[derive(Serialize)]
#[serde(untagged)]
enum Payload {
    Work(WorkView),
    Works(Vec<WorkView>),
    FirstMessage(FirstMessageView),
    IntakeTurn(IntakeTurnView),
    Timeline(Vec<IntakeTurnView>),
    RoeCandidate(RoeCandidateView),
    RoeLatest(RoeLatestView),
    RoeApproval(RoeApprovalView),
    RoeApprovalStatus(RoeApprovalStatusView),
    RunObservation(RunObservationView),
    RunHistory(Vec<crate::work_store::WorkRunHistoryEntry>),
    FindingDetail(FindingDetailView),
    EvidenceDetail(EvidenceDetailView),
    BrowserFrameDetail(BrowserFrameDetailView),
    Instruments(crate::work_store::InstrumentSelection),
    RunStart(StartStatus),
}

#[derive(Serialize)]
struct ErrorView {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Ok { ok: Payload },
    Error { error: ErrorView },
}

fn error(code: &'static str) -> Reply {
    Reply::Error {
        error: ErrorView { code, detail: None },
    }
}

fn id(raw: &str) -> Result<WorkId, Reply> {
    WorkId::from_str(raw).map_err(|_| error("invalid_input"))
}

fn found<T>(value: Option<T>) -> Result<T, Reply> {
    value.ok_or_else(|| error("not_found"))
}

async fn dispatch(
    store: &WorkStore,
    engine: &IntakeEngine,
    starts: &StartCoordinator,
    request: Request,
) -> Result<Payload, Reply> {
    let map = |e| match e {
        WorkStoreError::InvalidProposal(detail) => Reply::Error {
            error: ErrorView {
                code: "invalid_proposal",
                detail: Some(detail.chars().take(500).collect()),
            },
        },
        other => error(stdio_store_error(other)),
    };
    match request {
        Request::Create {
            request_id,
            first_message,
        } => Ok(Payload::Work(
            store
                .create_from_first_message(&request_id, &first_message)
                .await
                .map_err(map)?
                .into(),
        )),
        Request::List { offset, limit } => {
            if !(1..=100).contains(&limit) {
                return Err(error("invalid_page"));
            }
            Ok(Payload::Works(
                store
                    .list_page(offset, limit)
                    .await
                    .map_err(map)?
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            ))
        }
        Request::Get { id: raw } => Ok(Payload::Work(
            found(store.get(&id(&raw)?).await.map_err(map)?)?.into(),
        )),
        Request::FirstMessage { id: raw } => Ok(Payload::FirstMessage(
            found(store.first_message(&id(&raw)?).await.map_err(map)?)?.into(),
        )),
        Request::Provision { id: raw } => {
            let work = found(store.provision(&id(&raw)?).await.map_err(map)?)?;
            if work.state == crate::work_store::WorkState::Interviewing {
                engine.dispatch(work.id.clone());
            }
            Ok(Payload::Work(work.into()))
        }
        Request::IntakeSend {
            id: raw,
            request_id,
            text,
        } => {
            let work_id = id(&raw)?;
            let turn = found(
                store
                    .submit_intake_turn(&work_id, &request_id, &text)
                    .await
                    .map_err(map)?,
            )?;
            engine.dispatch(work_id);
            Ok(Payload::IntakeTurn(turn.into()))
        }
        Request::Timeline {
            id: raw,
            after_sequence,
            limit,
        } => Ok(Payload::Timeline(
            found(
                store
                    .intake_timeline(&id(&raw)?, after_sequence, limit)
                    .await
                    .map_err(map)?,
            )?
            .into_iter()
            .map(Into::into)
            .collect(),
        )),
        Request::RoePropose { id: raw, draft } => {
            let candidate = store
                .propose_roe_draft(&id(&raw)?, &draft)
                .await
                .map_err(map)?;
            Ok(Payload::RoeCandidate(roe_view(candidate)?))
        }
        Request::RoeLatest { id: raw } => {
            let candidate = store.latest_roe_candidate(&id(&raw)?).await.map_err(map)?;
            Ok(Payload::RoeLatest(RoeLatestView {
                candidate: candidate.map(roe_view).transpose()?,
            }))
        }
        Request::RoeApprove {
            id: raw,
            candidate_id,
            displayed_sha,
        } => {
            let approval = store
                .approve_roe(&id(&raw)?, &candidate_id, &displayed_sha)
                .await
                .map_err(map)?;
            Ok(Payload::RoeApproval(approval.into()))
        }
        Request::RoeApproval { id: raw } => {
            let approval = store.roe_approval(&id(&raw)?).await.map_err(map)?;
            Ok(Payload::RoeApprovalStatus(RoeApprovalStatusView {
                approval: approval.map(Into::into),
            }))
        }
        Request::RunObserve {
            id: raw,
            after_sequence,
            limit,
            intent_id,
        } => {
            if after_sequence < 0 || !(1..=4).contains(&limit) {
                return Err(error("invalid_page"));
            }
            let work_id = id(&raw)?;
            found(store.get(&work_id).await.map_err(map)?)?;
            let snapshot = if let Some(intent_id) = intent_id {
                store
                    .run_snapshot(&work_id, &intent_id)
                    .await
                    .map_err(map)?
                    .ok_or_else(|| error("not_found"))?
                    .into()
            } else {
                store.latest_run_snapshot(&work_id).await.map_err(map)?
            };
            let events = if let Some(run) = &snapshot {
                if let Some(generation) = &run.generation {
                    store
                        .run_events(&work_id, &run.intent_id, generation, after_sequence, limit)
                        .await
                        .map_err(map)?
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            Ok(Payload::RunObservation(RunObservationView {
                run: snapshot.map(|run| RunSnapshotView {
                    intent_id: run.intent_id,
                    client_request_id: run.client_request_id,
                    generation: run.generation,
                    state: run.state,
                }),
                events: events
                    .into_iter()
                    .map(|event| RunEventView {
                        sequence: event.sequence,
                        data: event.data,
                        created_at: event.created_at,
                    })
                    .collect(),
            }))
        }
        Request::RunHistory {
            id: raw,
            before_sequence,
            limit,
        } => {
            if !(1..=50).contains(&limit) || before_sequence.is_some_and(|value| value <= 0) {
                return Err(error("invalid_page"));
            }
            let work_id = id(&raw)?;
            found(store.get(&work_id).await.map_err(map)?)?;
            Ok(Payload::RunHistory(
                store
                    .run_history(&work_id, before_sequence, limit)
                    .await
                    .map_err(map)?,
            ))
        }
        Request::FindingDetail {
            id: raw,
            event_sequence,
        } => {
            let detail = store
                .finding_detail(&id(&raw)?, event_sequence)
                .await
                .map_err(map)?;
            Ok(Payload::FindingDetail(FindingDetailView { detail }))
        }
        Request::EvidenceDetail {
            id: raw,
            event_sequence,
        } => {
            let detail = store
                .evidence_detail(&id(&raw)?, event_sequence)
                .await
                .map_err(map)?;
            Ok(Payload::EvidenceDetail(EvidenceDetailView { detail }))
        }
        Request::BrowserFrameDetail {
            id: raw,
            event_sequence,
        } => {
            let detail = store
                .browser_frame_detail(&id(&raw)?, event_sequence)
                .await
                .map_err(map)?;
            Ok(Payload::BrowserFrameDetail(BrowserFrameDetailView {
                detail,
            }))
        }
        Request::InstrumentGet { id: raw } => Ok(Payload::Instruments(
            store.instrument_selection(&id(&raw)?).await.map_err(map)?,
        )),
        Request::InstrumentSet {
            id: raw,
            request_id,
            expected_revision,
            browser_enabled,
        } => Ok(Payload::Instruments(
            store
                .set_instrument_selection(
                    &id(&raw)?,
                    &request_id,
                    expected_revision,
                    browser_enabled,
                )
                .await
                .map_err(map)?,
        )),
        Request::RunStart {
            id: raw,
            request_id,
            candidate_id,
            displayed_sha,
            selection_revision,
        } => {
            let work_id = id(&raw)?;
            let status = match starts
                .start_with_selection(
                    work_id,
                    request_id.clone(),
                    candidate_id,
                    displayed_sha,
                    selection_revision,
                )
                .await
            {
                Ok(status) => status,
                Err(code) => StartStatus::Rejected { request_id, code },
            };
            Ok(Payload::RunStart(status))
        }
        Request::RunStartStatus {
            id: raw,
            request_id,
        } => Ok(Payload::RunStart(
            starts.status(&id(&raw)?, &request_id).await,
        )),
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "work frame too large",
        ));
    }
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut first = [0u8; 1];
    if reader.read(&mut first).await? == 0 {
        return Ok(None);
    }
    let mut header = [first[0], 0, 0, 0];
    reader.read_exact(&mut header[1..]).await?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid work frame length",
        ));
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes).await?;
    Ok(Some(bytes))
}

pub async fn serve(store: WorkStore) -> std::io::Result<()> {
    store
        .mark_interrupted_claims()
        .await
        .map_err(std::io::Error::other)?;
    store
        .mark_interrupted_intake()
        .await
        .map_err(std::io::Error::other)?;
    let engine = IntakeEngine::from_env(store.clone());
    let starts = StartCoordinator::new(store.clone());
    engine.resume_pending().await;
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    write_frame(&mut output, &serde_json::json!({"ready": true})).await?;
    while let Some(bytes) = read_frame(&mut input).await? {
        let request: Request = serde_json::from_slice(&bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid work request")
        })?;
        let reply = match dispatch(&store, &engine, &starts, request).await {
            Ok(ok) => Reply::Ok { ok },
            Err(error) => error,
        };
        write_frame(&mut output, &reply).await?;
    }
    starts.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod start_tests {
    use super::*;

    #[tokio::test]
    async fn invalid_start_is_a_definite_rejection_receipt() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let engine = IntakeEngine::from_env(store.clone());
        let starts = StartCoordinator::new(store.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let result = dispatch(
            &store,
            &engine,
            &starts,
            Request::RunStart {
                id: "work-550e8400-e29b-41d4-a716-446655440000".into(),
                request_id: request_id.clone(),
                candidate_id: "invalid".into(),
                displayed_sha: "0".repeat(64),
                selection_revision: 0,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("valid work ID must yield a Start receipt"));
        let wire = serde_json::to_value(Reply::Ok { ok: result }).unwrap();
        assert_eq!(wire["ok"]["state"], "rejected");
        assert_eq!(wire["ok"]["request_id"], request_id);
        assert_eq!(wire["ok"]["code"], "invalid_input");
        starts.shutdown().await;
    }
}
