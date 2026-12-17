use std::{collections::HashMap, path::PathBuf, process::Stdio, time::Duration};

use base64::Engine;
use reqwest::{Client, Method, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tauri::State;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::Mutex,
    time::timeout,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
// Two 1 MiB turn strings can expand sixfold as JSON escapes.
const MAX_RESPONSE_BYTES: usize = 16 * 1_048_576;

pub(crate) struct WorkRuntime {
    binary: PathBuf,
    home: PathBuf,
    client: Client,
    child: Mutex<Option<OwnedChild>>,
    pinned: Mutex<Option<PinnedCandidate>>,
    review: Mutex<HashMap<String, ReviewContext>>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ExpectedTurn {
    id: String,
    sequence: i64,
}
#[derive(Clone, Serialize)]
struct ExpectedCandidate {
    id: String,
    version: i64,
}
#[derive(Clone)]
struct ReviewContext {
    turn: Option<ExpectedTurn>,
    candidate: Option<ExpectedCandidate>,
    stale: bool,
}

impl ReviewContext {
    fn saved(&mut self, candidate: &PinnedCandidate) {
        self.candidate = Some(ExpectedCandidate {
            id: candidate.id.clone(),
            version: candidate.version,
        });
    }
}

#[derive(Serialize)]
pub(crate) struct ReviewView {
    ready: bool,
    turn_id: Option<String>,
    turn_sequence: Option<i64>,
    candidate: Option<RoePreview>,
}

struct OwnedChild {
    child: Child,
    port: u16,
    token: String,
}

#[derive(Clone)]
struct PinnedCandidate {
    work_id: String,
    id: String,
    version: i64,
    sequence: i64,
    bytes: Vec<u8>,
    sha256: String,
    policy_sha256: String,
}

#[derive(Serialize, Deserialize)]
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

#[derive(Deserialize)]
struct RoeCandidateWire {
    id: String,
    work_id: String,
    version: i64,
    context_turn_sequence: i64,
    document_base64: String,
    sha256: String,
    policy_sha256: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct RoePreview {
    id: String,
    version: i64,
    context_turn_sequence: i64,
    sha256: String,
    policy_sha256: String,
    document: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RoeReceipt {
    candidate_id: String,
    sha256: String,
    policy_sha256: String,
    publication_state: String,
    context_turn_sequence: i64,
    operator_action_id: String,
}

#[derive(Deserialize)]
struct Startup {
    port: u16,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct WorkView {
    id: String,
    title: String,
    state: String,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FirstMessageView {
    id: String,
    work_id: String,
    request_id: String,
    content: String,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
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

impl WorkRuntime {
    pub(crate) async fn has_child(&self) -> bool {
        self.child.lock().await.as_mut().is_some_and(|owned| {
            owned
                .child
                .try_wait()
                .ok()
                .is_none_or(|status| status.is_none())
        })
    }

    pub(crate) fn new(binary: PathBuf, home: PathBuf) -> Self {
        Self {
            binary,
            home,
            client: Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .expect("local HTTP client"),
            child: Mutex::new(None),
            pinned: Mutex::new(None),
            review: Mutex::new(HashMap::new()),
        }
    }

    async fn start(&self) -> Result<OwnedChild, String> {
        std::fs::create_dir_all(&self.home).map_err(|_| "Cannot create private work directory")?;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|_| "Cannot create local work secret")?;
        let model_environment = crate::model_settings::child_environment()?;
        let mut command = Command::new(&self.binary);
        if let Some(environment) = model_environment {
            command.envs(environment);
        }
        let mut child = command
            .arg("--home")
            .arg(&self.home)
            .arg("--port")
            .arg("0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "Cannot start local work service")?;
        let mut input = child.stdin.take().ok_or("Missing work service input")?;
        input
            .write_all(&secret)
            .await
            .map_err(|_| "Cannot send work service secret")?;
        drop(input); // work_server requires EOF after exactly 32 secret bytes.
        let output = child.stdout.take().ok_or("Missing work service output")?;
        let mut reader = BufReader::new(output.take(129));
        let mut line = String::new();
        let size = timeout(STARTUP_TIMEOUT, reader.read_line(&mut line))
            .await
            .map_err(|_| "Local work service startup timed out")?
            .map_err(|_| "Cannot read local work service startup")?;
        if size == 0 || size > 128 {
            return Err("Invalid local work service startup".into());
        }
        let startup: Startup =
            serde_json::from_str(&line).map_err(|_| "Invalid local work service startup")?;
        if startup.port == 0 {
            return Err("Invalid local work service port".into());
        }
        let owned = OwnedChild {
            child,
            port: startup.port,
            token: data_encoding::HEXLOWER.encode(&secret),
        };
        let mut retries = 0;
        loop {
            match self
                .request_with(&owned, Method::GET, "/v1/works?offset=0&limit=1", None)
                .await
            {
                Ok(_) => return Ok(owned),
                Err(error) if error == "Local work service unavailable" && retries < 9 => {
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn request_with(
        &self,
        child: &OwnedChild,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let url = format!("http://127.0.0.1:{}{path}", child.port);
        let mut request = self
            .client
            .request(method, url)
            .header("x-decepticon-work-auth", &child.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "Local work service unavailable")?;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err("Local work reply is too large".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Cannot read local work reply")?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err("Local work reply is too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let code = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| value.get("code")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| "service_error".into());
            let guidance = match code.as_str() {
                "needs_attention" => {
                    "This work needs attention. Review its local state before sending another message."
                }
                "request_conflict" if path.ends_with("/roe-candidates") => {
                    "RoE context changed. Review the updated conversation and scope before saving again."
                }
                "request_conflict" => {
                    "This message changed while it was being retried. Edit it and send again."
                }
                "invalid_input" => "Check the message and try again.",
                "body_too_large" => "This message is too large. Shorten it and try again.",
                "not_found" => "This work could not be found. Refresh the work list.",
                "unauthorized" => "The local work service lost its connection. Restart the app.",
                "storage_error" => {
                    "The local work could not be saved. Check available disk space and try again."
                }
                _ => "The local work service could not complete this request. Try again.",
            };
            return Err(guidance.into());
        }
        serde_json::from_slice(&bytes).map_err(|_| "Invalid local work reply".into())
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, String> {
        let mut guard = self.child.lock().await;
        let stopped = match guard.as_mut() {
            Some(owned) => owned
                .child
                .try_wait()
                .map_err(|_| "Cannot inspect local work service")?
                .is_some(),
            None => true,
        };
        if stopped {
            *guard = Some(self.start().await?);
        }
        let value = self
            .request_with(guard.as_ref().expect("child started"), method, path, body)
            .await?;
        serde_json::from_value(value).map_err(|_| "Invalid local work reply".into())
    }
}

fn work_path(id: &str, suffix: &str) -> Result<String, String> {
    if id.len() > 128
        || id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err("Invalid work identifier".into());
    }
    Ok(format!("/v1/works/{id}{suffix}"))
}

#[tauri::command]
pub(crate) async fn work_list(
    runtime: State<'_, WorkRuntime>,
    offset: u32,
) -> Result<Vec<WorkView>, String> {
    runtime
        .request(
            Method::GET,
            &format!("/v1/works?offset={offset}&limit=100"),
            None,
        )
        .await
}

#[tauri::command]
pub(crate) async fn work_get(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<WorkView, String> {
    runtime
        .request(Method::GET, &work_path(&id, "")?, None)
        .await
}

#[tauri::command]
pub(crate) async fn work_create(
    runtime: State<'_, WorkRuntime>,
    request_id: String,
    first_message: String,
) -> Result<WorkView, String> {
    runtime
        .request(
            Method::POST,
            "/v1/works",
            Some(serde_json::json!({"request_id": request_id, "first_message": first_message})),
        )
        .await
}

#[tauri::command]
pub(crate) async fn work_first_message(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<FirstMessageView, String> {
    runtime
        .request(Method::GET, &work_path(&id, "/first-message")?, None)
        .await
}

#[tauri::command]
pub(crate) async fn work_provision(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<WorkView, String> {
    runtime
        .request(Method::POST, &work_path(&id, "/provision")?, None)
        .await
}

#[tauri::command]
pub(crate) async fn work_intake_send(
    runtime: State<'_, WorkRuntime>,
    id: String,
    request_id: String,
    content: String,
) -> Result<IntakeTurnView, String> {
    runtime
        .request(
            Method::POST,
            &work_path(&id, "/intake-turns")?,
            Some(serde_json::json!({"request_id": request_id, "content": content})),
        )
        .await
}

#[tauri::command]
pub(crate) async fn work_timeline(
    runtime: State<'_, WorkRuntime>,
    id: String,
    after_sequence: i64,
) -> Result<Vec<IntakeTurnView>, String> {
    runtime
        .request(
            Method::GET,
            &work_path(
                &id,
                &format!("/intake-turns?after_sequence={after_sequence}"),
            )?,
            None,
        )
        .await
}

fn verified_candidate(
    wire: RoeCandidateWire,
    expected_work: &str,
) -> Result<(PinnedCandidate, RoePreview), String> {
    if wire.work_id != expected_work {
        return Err("RoE candidate belongs to another work".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&wire.document_base64)
        .map_err(|_| "Invalid RoE candidate bytes")?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != wire.sha256 {
        return Err("RoE candidate digest changed".into());
    }
    let document: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid RoE candidate document")?;
    if document
        .get("engagement_name")
        .and_then(|value| value.as_str())
        != Some(expected_work)
    {
        return Err("RoE candidate work changed".into());
    }
    let pinned = PinnedCandidate {
        work_id: expected_work.into(),
        id: wire.id.clone(),
        version: wire.version,
        sequence: wire.context_turn_sequence,
        bytes,
        sha256: digest.clone(),
        policy_sha256: wire.policy_sha256.clone(),
    };
    let preview = RoePreview {
        id: wire.id,
        version: wire.version,
        context_turn_sequence: wire.context_turn_sequence,
        sha256: digest,
        policy_sha256: wire.policy_sha256,
        document,
    };
    Ok((pinned, preview))
}

impl WorkRuntime {
    async fn capture_review(
        &self,
        id: &str,
        stale: bool,
        displayed_turn: Option<&ExpectedTurn>,
    ) -> Result<ReviewView, String> {
        self.review.lock().await.remove(id);
        let mut turns = Vec::new();
        let mut after = 0;
        loop {
            let page: Vec<IntakeTurnView> = self
                .request(
                    Method::GET,
                    &work_path(id, &format!("/intake-turns?after_sequence={after}"))?,
                    None,
                )
                .await?;
            if page.is_empty() {
                break;
            }
            if page[0].sequence <= after {
                return Err("Saved timeline did not advance".into());
            }
            after = page[0].sequence;
            turns.extend(page);
        }
        let turn = completed_context_turn(&turns);
        if !stale && !displayed_matches_context(turn.as_ref(), displayed_turn) {
            *self.pinned.lock().await = None;
            return Err(
                "RoE context changed. Refresh the conversation before reviewing scope.".into(),
            );
        }
        let candidate_wire: Option<RoeCandidateWire> = match self
            .request(Method::GET, &work_path(id, "/roe-candidates/latest")?, None)
            .await
        {
            Ok(candidate) => Some(candidate),
            Err(error) if error == "This work could not be found. Refresh the work list." => None,
            Err(error) => return Err(error),
        };
        let candidate = candidate_wire
            .map(|wire| verified_candidate(wire, id))
            .transpose()?;
        if !stale {
            *self.pinned.lock().await = candidate.as_ref().map(|(pinned, _)| pinned.clone());
        }
        let context = ReviewContext {
            turn: turn.clone(),
            candidate: candidate.as_ref().map(|(pinned, _)| ExpectedCandidate {
                id: pinned.id.clone(),
                version: pinned.version,
            }),
            stale,
        };
        self.review.lock().await.insert(id.to_owned(), context);
        Ok(ReviewView {
            ready: turn.is_some() && !stale,
            turn_id: turn.as_ref().map(|turn| turn.id.clone()),
            turn_sequence: turn.map(|turn| turn.sequence),
            candidate: candidate.map(|(_, preview)| preview),
        })
    }
}

fn completed_context_turn(turns: &[IntakeTurnView]) -> Option<ExpectedTurn> {
    if turns.iter().any(|turn| turn.state != "completed") {
        return None;
    }
    turns.last().map(|turn| ExpectedTurn {
        id: turn.id.clone(),
        sequence: turn.sequence,
    })
}

fn displayed_matches_context(
    context: Option<&ExpectedTurn>,
    displayed: Option<&ExpectedTurn>,
) -> bool {
    context.is_none() || context == displayed
}

#[tauri::command]
pub(crate) async fn work_roe_open(
    runtime: State<'_, WorkRuntime>,
    id: String,
    displayed_turn: Option<ExpectedTurn>,
) -> Result<ReviewView, String> {
    runtime
        .capture_review(&id, false, displayed_turn.as_ref())
        .await
}

#[tauri::command]
pub(crate) async fn work_roe_propose(
    runtime: State<'_, WorkRuntime>,
    id: String,
    draft: ScopeDraft,
) -> Result<RoePreview, String> {
    let context = runtime
        .review
        .lock()
        .await
        .get(&id)
        .cloned()
        .ok_or("Review the current conversation before saving scope")?;
    if context.stale {
        return Err(
            "RoE context changed. Review the updated conversation and scope before saving again."
                .into(),
        );
    }
    let turn = context
        .turn
        .ok_or("Wait for the conversation to finish before saving scope")?;
    let wire: RoeCandidateWire = match runtime
        .request(
            Method::POST,
            &work_path(&id, "/roe-candidates")?,
            Some(serde_json::json!({"draft": draft, "expected_turn": turn, "expected_candidate": context.candidate})),
        )
        .await {
            Ok(wire) => wire,
            Err(error) if error.starts_with("RoE context changed.") => {
                *runtime.pinned.lock().await = None;
                if let Some(review) = runtime.review.lock().await.get_mut(&id) { review.stale = true; }
                let _ = runtime.capture_review(&id, true, None).await;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
    let (candidate, preview) = verified_candidate(wire, &id)?;
    if let Some(review) = runtime.review.lock().await.get_mut(&id) {
        review.saved(&candidate);
    }
    *runtime.pinned.lock().await = Some(candidate);
    Ok(preview)
}

#[tauri::command]
pub(crate) async fn work_roe_latest(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<Option<RoePreview>, String> {
    let wire: RoeCandidateWire = match runtime
        .request(
            Method::GET,
            &work_path(&id, "/roe-candidates/latest")?,
            None,
        )
        .await
    {
        Ok(value) => value,
        Err(error) if error == "This work could not be found. Refresh the work list." => {
            *runtime.pinned.lock().await = None;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let (candidate, preview) = verified_candidate(wire, &id)?;
    *runtime.pinned.lock().await = Some(candidate);
    Ok(Some(preview))
}

#[tauri::command]
pub(crate) async fn work_roe_receipt(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<Option<RoeReceipt>, String> {
    match runtime
        .request(Method::GET, &work_path(&id, "/roe-approval")?, None)
        .await
    {
        Ok(value) => Ok(Some(value)),
        Err(error) if error == "This work could not be found. Refresh the work list." => Ok(None),
        Err(error) => Err(error),
    }
}

#[tauri::command]
pub(crate) async fn work_roe_approve(
    app: tauri::AppHandle,
    runtime: State<'_, WorkRuntime>,
    id: String,
    candidate_id: String,
    displayed_sha: String,
) -> Result<Option<RoeReceipt>, String> {
    let pinned = runtime
        .pinned
        .lock()
        .await
        .clone()
        .ok_or("Load the RoE preview before approval")?;
    if pinned.work_id != id || pinned.id != candidate_id || pinned.sha256 != displayed_sha {
        return Err("RoE review changed. Reload the candidate.".into());
    }
    let path = work_path(&id, "/roe-candidates/latest")?;
    let latest: RoeCandidateWire = runtime.request(Method::GET, &path, None).await?;
    let (current, _) = verified_candidate(latest, &id)?;
    if current.id != pinned.id
        || current.version != pinned.version
        || current.sequence != pinned.sequence
        || current.sha256 != pinned.sha256
        || current.policy_sha256 != pinned.policy_sha256
        || current.bytes != pinned.bytes
    {
        *runtime.pinned.lock().await = None;
        return Err("RoE review changed. Reload the candidate.".into());
    }
    let document: serde_json::Value =
        serde_json::from_slice(&pinned.bytes).map_err(|_| "Invalid RoE candidate document")?;
    let targets = document
        .get("machine_enforcement")
        .and_then(|v| v.get("in_scope"))
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let window = document
        .get("testing_window")
        .and_then(|v| v.as_str())
        .unwrap_or("unspecified");
    let prompt = format!(
        "Approve this local work scope?\n\nWork: {id}\nTargets: {targets}\nWindow: {window}\nSHA-256: {}",
        pinned.sha256
    );
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(prompt)
        .title("Approve Decepticon RoE")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Approve".into(),
            "Cancel".into(),
        ))
        .show(move |yes| {
            let _ = sender.send(yes);
        });
    if !receiver.await.map_err(|_| "RoE confirmation closed")? {
        return Ok(None);
    }
    // A second fetch closes the window during the native confirmation. WorkStore checks once more atomically.
    let latest: RoeCandidateWire = runtime.request(Method::GET, &path, None).await?;
    let (current, _) = verified_candidate(latest, &id)?;
    if current.id != pinned.id
        || current.version != pinned.version
        || current.sequence != pinned.sequence
        || current.sha256 != pinned.sha256
        || current.policy_sha256 != pinned.policy_sha256
        || current.bytes != pinned.bytes
    {
        *runtime.pinned.lock().await = None;
        return Err("RoE review changed. Reload the candidate.".into());
    }
    runtime
        .request(
            Method::POST,
            &work_path(&id, "/roe-approval")?,
            Some(serde_json::json!({"candidate_id": pinned.id, "displayed_sha": pinned.sha256})),
        )
        .await
        .map(Some)
}

#[cfg(test)]
mod roe_tests {
    use super::*;
    #[test]
    fn candidate_bytes_must_match_displayed_digest_and_work() {
        let bytes =
            br#"{"engagement_name":"work-1","machine_enforcement":{"in_scope":["example.test"]}}"#;
        let wire = |sha256: String| RoeCandidateWire {
            id: "candidate-1".into(),
            work_id: "work-1".into(),
            version: 1,
            context_turn_sequence: 2,
            document_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            sha256,
            policy_sha256: "policy".into(),
        };
        let digest = format!("{:x}", Sha256::digest(bytes));
        assert!(verified_candidate(wire(digest.clone()), "work-1").is_ok());
        assert!(verified_candidate(wire("0".repeat(64)), "work-1").is_err());
        assert!(verified_candidate(wire(digest), "work-2").is_err());
    }

    #[test]
    fn unfinished_or_earlier_unresolved_turn_blocks_review() {
        let turn = |sequence, state: &str| IntakeTurnView {
            sequence,
            id: format!("turn-{sequence}"),
            work_id: "work-1".into(),
            request_id: format!("request-{sequence}"),
            user_content: "scope".into(),
            assistant_content: None,
            state: state.into(),
            created_at: "now".into(),
        };
        assert!(completed_context_turn(&[turn(1, "completed"), turn(2, "pending")]).is_none());
        assert!(completed_context_turn(&[turn(1, "uncertain"), turn(2, "completed")]).is_none());
        let selected =
            completed_context_turn(&[turn(1, "completed"), turn(2, "completed")]).unwrap();
        assert_eq!((selected.id.as_str(), selected.sequence), ("turn-2", 2));
    }

    #[test]
    fn saved_candidate_becomes_next_expected_version() {
        let mut review = ReviewContext {
            turn: Some(ExpectedTurn {
                id: "turn-2".into(),
                sequence: 2,
            }),
            candidate: None,
            stale: false,
        };
        let candidate = |version| PinnedCandidate {
            work_id: "work-1".into(),
            id: format!("candidate-{version}"),
            version,
            sequence: 2,
            bytes: vec![],
            sha256: String::new(),
            policy_sha256: String::new(),
        };
        review.saved(&candidate(1));
        assert_eq!(
            review
                .candidate
                .as_ref()
                .map(|item| (item.id.as_str(), item.version)),
            Some(("candidate-1", 1))
        );
        review.saved(&candidate(2));
        assert_eq!(
            review
                .candidate
                .as_ref()
                .map(|item| (item.id.as_str(), item.version)),
            Some(("candidate-2", 2))
        );
    }

    #[test]
    fn initial_empty_and_older_transcripts_cannot_pin_completed_context() {
        let latest = ExpectedTurn {
            id: "turn-3".into(),
            sequence: 3,
        };
        let older = ExpectedTurn {
            id: "turn-2".into(),
            sequence: 2,
        };
        assert!(!displayed_matches_context(Some(&latest), None));
        assert!(!displayed_matches_context(Some(&latest), Some(&older)));
        assert!(displayed_matches_context(Some(&latest), Some(&latest)));
    }
}
