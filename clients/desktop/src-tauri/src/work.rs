use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tauri::State;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
};
use uuid::Uuid;

const MAX_FRAME_BYTES: usize = 8 * 1_048_576;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct WorkRuntime {
    child: Mutex<Option<OwnedWorkChild>>,
    binary: Option<PathBuf>,
}

struct OwnedWorkChild {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

async fn stop_child(mut owned: OwnedWorkChild) {
    let _ = owned.child.kill().await;
    let _ = owned.child.wait().await;
}

impl Drop for OwnedWorkChild {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Startup {
    ready: bool,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkState {
    Provisioning,
    Interviewing,
    NeedsAttention,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkView {
    id: String,
    title: String,
    state: WorkState,
    created_at: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FirstMessageView {
    id: String,
    work_id: String,
    request_id: String,
    content: String,
    created_at: String,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntakeTurnView {
    sequence: i64,
    id: String,
    work_id: String,
    request_id: String,
    user_content: String,
    assistant_content: Option<String>,
    state: String,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorView {
    code: String,
    detail: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeDraft {
    client: String,
    authorization_reference: String,
    start_date: String,
    end_date: String,
    testing_window: String,
    engagement_type: String,
    in_scope: Vec<String>,
    out_of_scope: Vec<String>,
    authorized_windows: Vec<[String; 2]>,
    prohibited_actions: Vec<String>,
    permitted_actions: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoeCandidateView {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoeLatestView {
    candidate: Option<RoeCandidateView>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoeApprovalView {
    candidate_id: String,
    sha256: String,
    policy_sha256: String,
    publication_state: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoeApprovalStatusView {
    approval: Option<RoeApprovalView>,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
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

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum RunStartView {
    Preparing {
        request_id: String,
    },
    Claimed {
        request_id: String,
        intent_id: String,
    },
    Rejected {
        request_id: String,
        code: String,
    },
    Unknown {
        request_id: String,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct RunObservationView {
    run: Option<serde_json::Value>,
    events: Vec<serde_json::Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FindingDetailRecord {
    id: String,
    revision: u64,
    label: String,
    title: String,
    severity: String,
    markdown: String,
    content_hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindingDetailView {
    detail: Option<FindingDetailRecord>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EvidenceDetailRecord {
    id: String,
    finding_id: String,
    revision: u64,
    path: String,
    sha256: String,
    text: Option<String>,
    data_b64: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceDetailView {
    detail: Option<EvidenceDetailRecord>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserFrameDetailRecord {
    event_sequence: i64,
    sha256: String,
    bytes: u64,
    width: u32,
    height: u32,
    data_b64: String,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserFrameDetailView {
    detail: Option<BrowserFrameDetailRecord>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstrumentSelectionView {
    revision: i64,
    browser_enabled: bool,
}

#[tauri::command]
pub(crate) async fn work_instrument_get(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<InstrumentSelectionView, String> {
    runtime
        .request(Request::InstrumentGet { id: work_id(&id)? })
        .await
}

#[tauri::command]
pub(crate) async fn work_instrument_set(
    runtime: State<'_, WorkRuntime>,
    id: String,
    request_id: String,
    expected_revision: i64,
    browser_enabled: bool,
) -> Result<InstrumentSelectionView, String> {
    runtime
        .request(Request::InstrumentSet {
            id: work_id(&id)?,
            request_id,
            expected_revision,
            browser_enabled,
        })
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply<T> {
    ok: Option<T>,
    error: Option<ErrorView>,
}

fn home() -> Result<PathBuf, String> {
    let path = match std::env::var_os("DECEPTICON_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => dirs::home_dir()
            .ok_or("The user home directory is unavailable.")?
            .join(".decepticon"),
    };
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err("DECEPTICON_HOME must be an absolute, normalized path.".into());
    }
    Ok(path)
}

fn work_server_binary(bundled: Option<&Path>) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("DECEPTICON_WORK_SERVER_BIN") {
        return std::fs::canonicalize(path)
            .map_err(|_| "The configured work server binary is unavailable.".into());
    }
    if let Some(path) = bundled {
        return Ok(path.to_path_buf());
    }
    let current =
        std::env::current_exe().map_err(|_| "The desktop application path is unavailable.")?;
    let name = if cfg!(windows) {
        "work_server.exe"
    } else {
        "work_server"
    };
    Ok(current
        .parent()
        .ok_or("The desktop application directory is unavailable.")?
        .join(name))
}

async fn read_frame(input: &mut ChildStdout) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    input
        .read_exact(&mut header)
        .await
        .map_err(|_| "The work server pipe closed.")?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err("The work server frame is invalid or too large.".into());
    }
    let mut body = vec![0u8; length];
    input
        .read_exact(&mut body)
        .await
        .map_err(|_| "The work server response was incomplete.")?;
    Ok(body)
}

async fn write_frame(input: &mut ChildStdin, request: &Request) -> Result<(), String> {
    let body = serde_json::to_vec(request).map_err(|_| "The work request could not be encoded.")?;
    if body.is_empty() || body.len() > MAX_FRAME_BYTES {
        return Err("The work request is too large.".into());
    }
    input
        .write_all(&(body.len() as u32).to_be_bytes())
        .await
        .map_err(|_| "The work server pipe closed.")?;
    input
        .write_all(&body)
        .await
        .map_err(|_| "The work server pipe closed.")?;
    input
        .flush()
        .await
        .map_err(|_| "The work server pipe closed.".into())
}

async fn spawn_work_server(path: &Path, bundled: Option<&Path>) -> Result<OwnedWorkChild, String> {
    let mut command = Command::new(work_server_binary(bundled)?);
    if let Some(environment) = crate::settings::child_environment()? {
        command.envs(environment);
    }
    let mut child = command
        .arg("--home")
        .arg(path)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Could not start the local work server.")?;
    let started = async {
        let input = child
            .stdin
            .take()
            .ok_or("The work server input channel is unavailable.")?;
        let mut output = child
            .stdout
            .take()
            .ok_or("The work server output channel is unavailable.")?;
        let ready = timeout(STARTUP_TIMEOUT, read_frame(&mut output))
            .await
            .map_err(|_| "The work server did not become ready in time.")??;
        let announcement: Startup = serde_json::from_slice(&ready)
            .map_err(|_| "The work server readiness frame is invalid.")?;
        if !announcement.ready {
            return Err("The work server did not become ready.".into());
        }
        if child
            .try_wait()
            .map_err(|_| "Could not inspect the work server process.")?
            .is_some()
        {
            return Err("The work server exited during startup.".into());
        }
        Ok((input, output))
    }
    .await;
    let (input, output) = match started {
        Ok(pipes) => pipes,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error);
        }
    };
    Ok(OwnedWorkChild {
        child,
        input,
        output,
    })
}

impl WorkRuntime {
    pub(crate) async fn has_child(&self) -> bool {
        self.child.lock().await.is_some()
    }
    pub(crate) fn with_resource(binary: PathBuf) -> Self {
        Self {
            child: Mutex::new(None),
            binary: Some(binary),
        }
    }

    async fn request<T: DeserializeOwned>(&self, request: Request) -> Result<T, String> {
        let mut slot = self.child.lock().await;
        if let Some(owned) = slot.as_mut()
            && owned
                .child
                .try_wait()
                .map_err(|_| "Could not inspect the work server process.")?
                .is_some()
        {
            *slot = None;
        }
        if slot.is_none() {
            *slot = Some(spawn_work_server(&home()?, self.binary.as_deref()).await?);
        }
        let owned = slot.as_mut().ok_or("The work server is unavailable.")?;
        let response = timeout(REQUEST_TIMEOUT, async {
            write_frame(&mut owned.input, &request).await?;
            read_frame(&mut owned.output).await
        })
        .await;
        let bytes = match response {
            Ok(Ok(bytes)) => bytes,
            _ => {
                if let Some(owned) = slot.take() {
                    stop_child(owned).await;
                }
                return Err(
                    "The work server request failed; check work state before retrying.".into(),
                );
            }
        };
        let reply: Reply<T> = match serde_json::from_slice(&bytes) {
            Ok(reply) => reply,
            Err(_) => {
                if let Some(owned) = slot.take() {
                    stop_child(owned).await;
                }
                return Err("The work server response was invalid.".into());
            }
        };
        match (reply.ok, reply.error) {
            (Some(ok), None) => Ok(ok),
            (None, Some(error)) => Err(error
                .detail
                .unwrap_or_else(|| format!("The work server returned {}.", error.code))),
            _ => {
                if let Some(owned) = slot.take() {
                    stop_child(owned).await;
                }
                Err("The work server response was invalid.".into())
            }
        }
    }
}

fn work_id(id: &str) -> Result<String, String> {
    let uuid = id.strip_prefix("work-").ok_or("Invalid work ID.")?;
    let parsed = Uuid::parse_str(uuid).map_err(|_| "Invalid work ID.")?;
    if parsed.to_string() != uuid {
        return Err("Invalid work ID.".into());
    }
    Ok(id.to_owned())
}

#[tauri::command]
pub(crate) async fn work_create(
    runtime: State<'_, WorkRuntime>,
    request_id: String,
    first_message: String,
) -> Result<WorkView, String> {
    runtime
        .request(Request::Create {
            request_id,
            first_message,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_list(
    runtime: State<'_, WorkRuntime>,
    offset: u32,
    limit: u32,
) -> Result<Vec<WorkView>, String> {
    if !(1..=100).contains(&limit) {
        return Err("Work page limit must be between 1 and 100.".into());
    }
    runtime.request(Request::List { offset, limit }).await
}

#[tauri::command]
pub(crate) async fn work_get(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<WorkView, String> {
    runtime.request(Request::Get { id: work_id(&id)? }).await
}

#[tauri::command]
pub(crate) async fn work_first_message(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<FirstMessageView, String> {
    runtime
        .request(Request::FirstMessage { id: work_id(&id)? })
        .await
}

#[tauri::command]
pub(crate) async fn work_provision(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<WorkView, String> {
    runtime
        .request(Request::Provision { id: work_id(&id)? })
        .await
}

#[tauri::command]
pub(crate) async fn work_intake_send(
    runtime: State<'_, WorkRuntime>,
    id: String,
    request_id: String,
    text: String,
) -> Result<IntakeTurnView, String> {
    runtime
        .request(Request::IntakeSend {
            id: work_id(&id)?,
            request_id,
            text,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_timeline(
    runtime: State<'_, WorkRuntime>,
    id: String,
    after_sequence: i64,
    limit: u32,
) -> Result<Vec<IntakeTurnView>, String> {
    if after_sequence < 0 || limit != 1 {
        return Err("Invalid timeline page.".into());
    }
    runtime
        .request(Request::Timeline {
            id: work_id(&id)?,
            after_sequence,
            limit,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_roe_propose(
    runtime: State<'_, WorkRuntime>,
    id: String,
    draft: ScopeDraft,
) -> Result<RoeCandidateView, String> {
    runtime
        .request(Request::RoePropose {
            id: work_id(&id)?,
            draft,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_roe_latest(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<Option<RoeCandidateView>, String> {
    let latest: RoeLatestView = runtime
        .request(Request::RoeLatest { id: work_id(&id)? })
        .await?;
    Ok(latest.candidate)
}

#[tauri::command]
pub(crate) async fn work_roe_approve(
    runtime: State<'_, WorkRuntime>,
    id: String,
    candidate_id: String,
    displayed_sha: String,
) -> Result<RoeApprovalView, String> {
    runtime
        .request(Request::RoeApprove {
            id: work_id(&id)?,
            candidate_id,
            displayed_sha,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_roe_approval(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<Option<RoeApprovalView>, String> {
    let status: RoeApprovalStatusView = runtime
        .request(Request::RoeApproval { id: work_id(&id)? })
        .await?;
    Ok(status.approval)
}

#[tauri::command]
pub(crate) async fn work_run_observe(
    runtime: State<'_, WorkRuntime>,
    id: String,
    after_sequence: i64,
    limit: u32,
    intent_id: Option<String>,
) -> Result<RunObservationView, String> {
    if after_sequence < 0 || !(1..=4).contains(&limit) {
        return Err("Invalid run event page.".into());
    }
    runtime
        .request(Request::RunObserve {
            id: work_id(&id)?,
            after_sequence,
            limit,
            intent_id,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_run_history(
    runtime: State<'_, WorkRuntime>,
    id: String,
    before_sequence: Option<i64>,
    limit: u32,
) -> Result<Vec<serde_json::Value>, String> {
    if !(1..=50).contains(&limit) || before_sequence.is_some_and(|value| value <= 0) {
        return Err("Invalid run history page.".into());
    }
    runtime
        .request(Request::RunHistory {
            id: work_id(&id)?,
            before_sequence,
            limit,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_finding_detail(
    runtime: State<'_, WorkRuntime>,
    id: String,
    event_sequence: i64,
) -> Result<Option<FindingDetailRecord>, String> {
    if event_sequence <= 0 {
        return Err("Invalid finding event sequence.".into());
    }
    let response: FindingDetailView = runtime
        .request(Request::FindingDetail {
            id: work_id(&id)?,
            event_sequence,
        })
        .await?;
    Ok(response.detail)
}

#[tauri::command]
pub(crate) async fn work_evidence_detail(
    runtime: State<'_, WorkRuntime>,
    id: String,
    event_sequence: i64,
) -> Result<Option<EvidenceDetailRecord>, String> {
    if event_sequence <= 0 {
        return Err("Invalid evidence event sequence.".into());
    }
    let response: EvidenceDetailView = runtime
        .request(Request::EvidenceDetail {
            id: work_id(&id)?,
            event_sequence,
        })
        .await?;
    Ok(response.detail)
}

#[tauri::command]
pub(crate) async fn work_browser_frame_detail(
    runtime: State<'_, WorkRuntime>,
    id: String,
    event_sequence: i64,
) -> Result<Option<BrowserFrameDetailRecord>, String> {
    if event_sequence <= 0 {
        return Err("Invalid browser frame event sequence.".into());
    }
    let response: BrowserFrameDetailView = runtime
        .request(Request::BrowserFrameDetail {
            id: work_id(&id)?,
            event_sequence,
        })
        .await?;
    Ok(response.detail)
}

#[tauri::command]
pub(crate) async fn work_run_start(
    runtime: State<'_, WorkRuntime>,
    id: String,
    request_id: String,
    candidate_id: String,
    displayed_sha: String,
    selection_revision: i64,
) -> Result<RunStartView, String> {
    runtime
        .request(Request::RunStart {
            id: work_id(&id)?,
            request_id,
            candidate_id,
            displayed_sha,
            selection_revision,
        })
        .await
}

#[tauri::command]
pub(crate) async fn work_run_start_status(
    runtime: State<'_, WorkRuntime>,
    id: String,
    request_id: String,
) -> Result<RunStartView, String> {
    runtime
        .request(Request::RunStartStatus {
            id: work_id(&id)?,
            request_id,
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn work_id_rejects_metacharacters() {
        assert!(work_id("work-550e8400-e29b-41d4-a716-446655440000").is_ok());
        assert!(work_id("work-550e8400-e29b-41d4-a716-446655440000/../").is_err());
        assert!(work_id("work-550E8400-e29b-41d4-a716-446655440000").is_err());
    }

    #[tokio::test]
    #[ignore = "set DECEPTICON_WORK_SERVER_BIN to the built work_server binary"]
    async fn real_child_stdio_flow_and_pipe_lifetime() {
        assert!(std::env::var_os("DECEPTICON_WORK_SERVER_BIN").is_some());
        let path = std::env::temp_dir().join(format!("decepticon-tauri-work-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let runtime = WorkRuntime {
            child: Mutex::new(Some(spawn_work_server(&path, None).await.unwrap())),
            binary: None,
        };
        let created: WorkView = runtime
            .request(Request::Create {
                request_id: "first".into(),
                first_message: "Assess example.com".into(),
            })
            .await
            .unwrap();
        assert_eq!(created.state, WorkState::Provisioning);
        let recovered: WorkView = runtime
            .request(Request::Get {
                id: created.id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(recovered, created);
        let listed: Vec<WorkView> = runtime
            .request(Request::List {
                offset: 0,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(listed, vec![created]);
        let message: FirstMessageView = runtime
            .request(Request::FirstMessage {
                id: recovered.id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(message.content, "Assess example.com");
        let prepared: WorkView = runtime
            .request(Request::Provision {
                id: recovered.id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(prepared.state, WorkState::Interviewing);
        let mut owned = runtime.child.lock().await.take().unwrap();
        owned.input.shutdown().await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = owned.child.try_wait().unwrap() {
                assert!(status.success(), "work server failed after pipe close");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "server survived parent pipe close"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(owned);
        let restarted = spawn_work_server(&path, None).await.unwrap();
        let runtime = WorkRuntime {
            child: Mutex::new(Some(restarted)),
            binary: None,
        };
        let after_restart: WorkView = runtime
            .request(Request::Get { id: recovered.id })
            .await
            .unwrap();
        assert_eq!(after_restart, prepared);
        let mut final_child = runtime.child.lock().await.take().unwrap();
        final_child.input.shutdown().await.unwrap();
        final_child.child.wait().await.unwrap();
        drop(runtime);
        std::fs::remove_dir_all(&path).unwrap();
    }
}
