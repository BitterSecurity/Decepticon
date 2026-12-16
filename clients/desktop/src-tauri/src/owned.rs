use chrono::DateTime;
use data_encoding::HEXLOWER;
use hmac::{Hmac, Mac};
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::{
    io::Write,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tauri::State;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::quantum::{self, Session, Transcript};

const MAX_PAGE_BYTES: usize = 65_536;
type HmacSha256 = Hmac<Sha256>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnedSessionRow {
    thread_id: String,
    assistant_id: String,
    updated_at: String,
    status: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnedSessionPage {
    schema_version: u32,
    nonce: String,
    generation: String,
    engagement: String,
    workspace_path: String,
    offset: usize,
    rows: Vec<OwnedSessionRow>,
    next_offset: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedSessionPage {
    page: OwnedSessionPage,
    mac: String,
}

#[derive(Clone, Copy)]
pub(crate) struct ExpectedPage<'a> {
    pub nonce: &'a str,
    pub generation: &'a str,
    pub engagement: &'a str,
    pub workspace_path: &'a str,
    pub offset: usize,
}

pub(crate) fn verify_page(
    body: &[u8],
    page_key: &[u8; 32],
    expected: &ExpectedPage<'_>,
) -> Result<Vec<Session>, String> {
    if body.len() > MAX_PAGE_BYTES {
        return Err("The owned session page is too large.".into());
    }
    let signed: SignedSessionPage = serde_json::from_slice(body)
        .map_err(|_| "The owned session page is malformed.".to_string())?;
    let page = signed.page;
    if page.schema_version != 1
        || Uuid::parse_str(&page.nonce).is_err()
        || Uuid::parse_str(&page.generation).is_err()
        || page.nonce != expected.nonce
        || page.generation != expected.generation
        || page.engagement != expected.engagement
        || page.workspace_path != expected.workspace_path
        || page.offset != expected.offset
        || page.offset > 10_000
        || page.rows.len() > 20
        || page
            .next_offset
            .is_some_and(|next| next != page.offset + page.rows.len() || next > 10_020)
    {
        return Err("The owned session page does not match this request.".into());
    }
    let mac_bytes = HEXLOWER
        .decode(signed.mac.as_bytes())
        .map_err(|_| "The owned session page has an invalid MAC.".to_string())?;
    if mac_bytes.len() != 32 {
        return Err("The owned session page has an invalid MAC.".into());
    }
    let canonical = serde_json::to_vec(&page)
        .map_err(|_| "The owned session page could not be verified.".to_string())?;
    let mut mac = HmacSha256::new_from_slice(page_key)
        .map_err(|_| "The owned session page could not be verified.".to_string())?;
    mac.update(&canonical);
    let actual = mac.finalize().into_bytes();
    if !bool::from(actual.as_slice().ct_eq(mac_bytes.as_slice())) {
        return Err("The owned session page has an invalid MAC.".into());
    }
    let mut seen = std::collections::HashSet::new();
    page.rows
        .into_iter()
        .map(|row| {
            if Uuid::parse_str(&row.thread_id).is_err()
                || !seen.insert(row.thread_id.clone())
                || DateTime::parse_from_rfc3339(&row.updated_at).is_err()
                || !matches!(
                    row.assistant_id.as_str(),
                    "decepticon" | "soundwave" | "autohunt" | "autobot"
                )
                || !matches!(
                    row.status.as_str(),
                    "idle" | "busy" | "interrupted" | "error" | "unknown"
                )
            {
                return Err("The owned session page has an invalid row.".into());
            }
            Ok(Session {
                thread_id: row.thread_id,
                assistant_id: row.assistant_id,
                updated_at: row.updated_at,
                status: row.status,
            })
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct OwnedRuntime {
    child: Mutex<Option<OwnedChild>>,
}

struct OwnedChild {
    child: Child,
    origin: String,
    auth_token: String,
    page_key: [u8; 32],
    generation: Option<String>,
    engagement: String,
    workspace_path: String,
    active_run: Option<OwnedRun>,
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn derive(master: &[u8; 32], label: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(master).expect("HMAC key length");
    mac.update(label);
    mac.finalize().into_bytes().into()
}

fn server_binary() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("DECEPTICON_DESKTOP_SERVER_BIN") {
        return std::fs::canonicalize(path)
            .map_err(|_| "The configured desktop Quantum binary is unavailable.".into());
    }
    let executable =
        std::env::current_exe().map_err(|_| "The desktop application path is unavailable.")?;
    let name = if cfg!(windows) {
        "desktop_server.exe"
    } else {
        "desktop_server"
    };
    executable
        .parent()
        .ok_or_else(|| "The desktop application directory is unavailable.".into())
        .map(|directory| directory.join(name))
}

fn fresh_secret() -> [u8; 32] {
    let mut secret = [0; 32];
    secret[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    secret[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    secret
}

fn spawn_child(engagement: String, workspace_path: String) -> Result<OwnedChild, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|_| "Could not reserve a local Quantum port.")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not read the local Quantum port.")?
        .port();
    drop(listener);
    let master = fresh_secret();
    let page_key = derive(&master, b"decepticon-desktop-page-v1");
    let auth_token = HEXLOWER.encode(&derive(&master, b"decepticon-desktop-api-v1"));
    let mut child = Command::new(server_binary()?)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .env("DECEPTICON_OWNED_BOOTSTRAP", "1")
        .env("DECEPTICON_ENGAGEMENT", &engagement)
        .env("DECEPTICON_RUNTIME_WORKSPACE_PATH", &workspace_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start the local Rust Quantum server.")?;
    if child
        .stdin
        .take()
        .ok_or("The local Quantum bootstrap channel is unavailable.")?
        .write_all(&master)
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Could not complete the local Quantum bootstrap.".into());
    }
    Ok(OwnedChild {
        child,
        origin: format!("http://127.0.0.1:{port}"),
        auth_token,
        page_key,
        generation: None,
        engagement,
        workspace_path,
        active_run: None,
    })
}

fn local_client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|_| "Could not initialize the owned Quantum client.".into())
}

async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if !response.status().is_success() {
        return Err(format!(
            "Owned Quantum returned HTTP {}.",
            response.status()
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "The owned Quantum response failed.")?
    {
        if chunk.len() > MAX_PAGE_BYTES - body.len() {
            return Err("The owned session page is too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn untrusted_generation(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "The owned session page is malformed.")?;
    value
        .get("page")
        .and_then(|page| page.get("generation"))
        .and_then(serde_json::Value::as_str)
        .filter(|generation| Uuid::parse_str(generation).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| "The owned server generation is missing.".into())
}

impl OwnedChild {
    async fn sessions(&mut self, client: &Client) -> Result<Vec<Session>, String> {
        if self
            .child
            .try_wait()
            .map_err(|_| "Could not inspect the local Quantum process.")?
            .is_some()
        {
            return Err("The local Quantum process has exited.".into());
        }
        let nonce = Uuid::new_v4().to_string();
        let response = client
            .get(format!(
                "{}/_decepticon/owned/sessions?nonce={nonce}",
                self.origin
            ))
            .header("x-decepticon-desktop-auth", &self.auth_token)
            .send()
            .await
            .map_err(|_| "Could not read the owned Quantum session page.")?;
        let body = bounded_body(response).await?;
        let generation = match &self.generation {
            Some(generation) => generation.clone(),
            None => untrusted_generation(&body)?,
        };
        let expected = ExpectedPage {
            nonce: &nonce,
            generation: &generation,
            engagement: &self.engagement,
            workspace_path: &self.workspace_path,
            offset: 0,
        };
        let sessions = verify_page(&body, &self.page_key, &expected)?;
        if self
            .child
            .try_wait()
            .map_err(|_| "Could not inspect the local Quantum process.")?
            .is_some()
        {
            return Err("The local Quantum process exited during the read.".into());
        }
        self.generation.get_or_insert(generation);
        Ok(sessions)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OwnedRun {
    thread_id: String,
    run_id: String,
    assistant_id: &'static str,
    status: String,
}

impl OwnedRun {
    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "pending" | "running" | "cancel_requested"
        )
    }
}

impl OwnedChild {
    async fn run_status(&mut self, client: &Client) -> Result<Option<OwnedRun>, String> {
        let Some(ticket) = self.active_run.clone() else {
            return Ok(None);
        };
        self.sessions(client).await?;
        if ticket.status == "rolled_back" {
            return Ok(Some(ticket));
        }
        let response = client
            .get(format!(
                "{}/threads/{}/runs/{}",
                self.origin, ticket.thread_id, ticket.run_id
            ))
            .header("x-decepticon-desktop-auth", &self.auth_token)
            .send()
            .await
            .map_err(|_| "Could not read the local run status.")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND
            && ticket.status == "cancel_requested"
        {
            self.sessions(client).await?;
            let mut rolled_back = ticket;
            rolled_back.status = "rolled_back".into();
            self.active_run = Some(rolled_back.clone());
            return Ok(Some(rolled_back));
        }
        let record = quantum::read_limit(response, MAX_PAGE_BYTES).await?;
        let status = record
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| {
                matches!(
                    *status,
                    "pending" | "running" | "success" | "error" | "interrupted" | "timeout"
                )
            })
            .ok_or("The local run returned an invalid status.")?;
        if record.get("thread_id").and_then(Value::as_str) != Some(ticket.thread_id.as_str())
            || record.get("run_id").and_then(Value::as_str) != Some(ticket.run_id.as_str())
        {
            return Err("The local run returned a different identity.".into());
        }
        let mut result = ticket.clone();
        result.status =
            if ticket.status == "cancel_requested" && matches!(status, "pending" | "running") {
                "cancel_requested".into()
            } else {
                status.into()
            };
        self.sessions(client).await?;
        self.active_run = Some(result.clone());
        Ok(Some(result))
    }

    async fn start_planning(
        &mut self,
        client: &Client,
        message: &str,
        existing_thread: Option<&str>,
    ) -> Result<OwnedRun, String> {
        if self
            .run_status(client)
            .await?
            .is_some_and(|run| run.active())
        {
            return Err("Finish or cancel the current run before sending another message.".into());
        }
        let purpose = quantum::read_limit(
            client
                .get(format!(
                    "{}/_decepticon/roles/soundwave/purpose",
                    self.origin
                ))
                .header("x-decepticon-desktop-auth", &self.auth_token)
                .send()
                .await
                .map_err(|_| "Could not verify the planning role.")?,
            MAX_PAGE_BYTES,
        )
        .await?;
        if purpose.get("role").and_then(Value::as_str) != Some("soundwave")
            || purpose.get("purpose").and_then(Value::as_str) != Some("planning")
        {
            return Err(
                "The connected server does not identify Soundwave as a planning role.".into(),
            );
        }
        let thread_id = if let Some(thread_id) = existing_thread {
            if Uuid::parse_str(thread_id).is_err()
                || !self
                    .sessions(client)
                    .await?
                    .iter()
                    .any(|row| row.thread_id == thread_id && row.assistant_id == "soundwave")
            {
                return Err("Choose a signed Soundwave planning session.".into());
            }
            thread_id.to_owned()
        } else {
            let thread_id = Uuid::new_v4().to_string();
            let title = message.chars().take(100).collect::<String>();
            let response = client
                .post(format!("{}/threads", self.origin))
                .header("x-decepticon-desktop-auth", &self.auth_token)
                .json(&serde_json::json!({
                    "thread_id": thread_id,
                    "metadata": {
                        "engagement_name": self.engagement,
                        "workspace_path": self.workspace_path,
                        "assistantId": "soundwave",
                        "title": title,
                    }
                }))
                .send()
                .await
                .map_err(|_| "Could not create the local planning session.")?;
            let created = quantum::read_limit(response, MAX_PAGE_BYTES).await?;
            if created.get("thread_id").and_then(Value::as_str) != Some(&thread_id)
                || !created.get("metadata").is_some_and(|metadata| {
                    quantum::scoped(metadata, &self.engagement, &self.workspace_path)
                })
            {
                return Err("The server created a session outside this scope.".into());
            }
            if !self
                .sessions(client)
                .await?
                .iter()
                .any(|row| row.thread_id == thread_id)
            {
                return Err("The new planning session is absent from the signed page.".into());
            }
            thread_id
        };
        let response = client
            .post(format!("{}/threads/{thread_id}/runs", self.origin))
            .header("x-decepticon-desktop-auth", &self.auth_token)
            .json(&serde_json::json!({
                "assistant_id": "soundwave",
                "input": {"messages": [{"role": "user", "content": message}]},
                "config": {
                    "configurable": {
                        "engagement_name": self.engagement,
                        "workspace_path": self.workspace_path,
                    }
                },
                "stream_mode": ["values", "updates", "custom"],
                "resumable": true,
                "on_disconnect": "continue",
            }))
            .send()
            .await
            .map_err(|_| "Could not start the local planning run.")?;
        let created = quantum::read_limit(response, MAX_PAGE_BYTES).await?;
        let run_id = created
            .get("run_id")
            .and_then(Value::as_str)
            .filter(|id| Uuid::parse_str(id).is_ok())
            .ok_or("The planning run has no valid ID.")?;
        let status = created
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| matches!(*status, "pending" | "running"))
            .ok_or("The planning run did not enter a pending state.")?;
        if created.get("thread_id").and_then(Value::as_str) != Some(thread_id.as_str()) {
            return Err("The planning run returned a different thread.".into());
        }
        self.sessions(client).await?;
        let ticket = OwnedRun {
            thread_id,
            run_id: run_id.into(),
            assistant_id: "soundwave",
            status: status.into(),
        };
        self.active_run = Some(ticket.clone());
        Ok(ticket)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OwnedStatus {
    state: &'static str,
    detail: &'static str,
    engagement: Option<String>,
    workspace_path: Option<String>,
    run: Option<OwnedRun>,
}

impl OwnedChild {
    fn status_snapshot(&mut self) -> Result<Option<OwnedStatus>, String> {
        let exited = self
            .child
            .try_wait()
            .map_err(|_| "Could not inspect the local Quantum process.")?
            .is_some();
        if exited && self.active_run.is_none() {
            return Ok(None);
        }
        Ok(Some(OwnedStatus {
            state: if exited {
                "unavailable"
            } else {
                "authenticated"
            },
            detail: if exited {
                "The local Quantum process exited. Check its last run before starting a new process."
            } else {
                "A signed local Quantum process is connected. Native port and file ownership checks are pending."
            },
            engagement: Some(self.engagement.clone()),
            workspace_path: Some(self.workspace_path.clone()),
            run: self.active_run.clone(),
        }))
    }
}

#[tauri::command]
pub(crate) async fn owned_connect(
    engagement: String,
    legacy: bool,
    runtime: State<'_, OwnedRuntime>,
) -> Result<OwnedStatus, String> {
    if !crate::quantum::valid_engagement(&engagement) {
        return Err("Enter a valid engagement name.".into());
    }
    let workspace_path = if legacy {
        format!("/workspace/{engagement}")
    } else {
        "/workspace".into()
    };
    let mut slot = runtime.child.lock().await;
    if let Some(current) = slot.as_mut()
        && current
            .run_status(&local_client()?)
            .await?
            .is_some_and(|run| run.active())
    {
        return Err("Cancel or finish the current run before changing scope.".into());
    }
    let mut child = spawn_child(engagement, workspace_path)?;
    let client = local_client()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if child
            .child
            .try_wait()
            .map_err(|_| "Could not inspect the local Quantum process.")?
            .is_some()
        {
            return Err("The local Quantum server exited during startup. Check its model and workspace configuration.".into());
        }
        if client
            .get(format!("{}/ok", child.origin))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        if Instant::now() >= deadline {
            return Err("The local Quantum server did not become ready.".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    child.sessions(&client).await?;
    *slot = Some(child);
    Ok(OwnedStatus {
        state: "authenticated",
        detail: "A child Quantum process returned a signed session page. Native port and file ownership checks are pending.",
        engagement: slot.as_ref().map(|child| child.engagement.clone()),
        workspace_path: slot.as_ref().map(|child| child.workspace_path.clone()),
        run: None,
    })
}

#[tauri::command]
pub(crate) async fn owned_sessions(
    engagement: String,
    legacy: bool,
    runtime: State<'_, OwnedRuntime>,
) -> Result<Vec<Session>, String> {
    let workspace_path = if legacy {
        format!("/workspace/{engagement}")
    } else {
        "/workspace".into()
    };
    let mut slot = runtime.child.lock().await;
    let child = slot
        .as_mut()
        .ok_or("Connect the local Quantum process first.")?;
    if child.engagement != engagement || child.workspace_path != workspace_path {
        return Err("The connected process belongs to a different scope.".into());
    }
    child.sessions(&local_client()?).await
}

#[tauri::command]
pub(crate) async fn owned_transcript(
    thread_id: String,
    engagement: String,
    legacy: bool,
    runtime: State<'_, OwnedRuntime>,
) -> Result<Transcript, String> {
    if Uuid::parse_str(&thread_id).is_err() {
        return Err("Choose a valid scoped session.".into());
    }
    let workspace_path = if legacy {
        format!("/workspace/{engagement}")
    } else {
        "/workspace".into()
    };
    let mut slot = runtime.child.lock().await;
    let child = slot
        .as_mut()
        .ok_or("Connect the local Quantum process first.")?;
    if child.engagement != engagement || child.workspace_path != workspace_path {
        return Err("The connected process belongs to a different scope.".into());
    }
    let client = local_client()?;
    if !child
        .sessions(&client)
        .await?
        .iter()
        .any(|session| session.thread_id == thread_id)
    {
        return Err("The selected session is not on the signed page.".into());
    }
    let record = quantum::read_limit(
        client
            .get(format!("{}/threads/{thread_id}", child.origin))
            .header("x-decepticon-desktop-auth", &child.auth_token)
            .send()
            .await
            .map_err(|_| "Could not read the authenticated thread.")?,
        MAX_PAGE_BYTES,
    )
    .await?;
    if record.get("thread_id").and_then(Value::as_str) != Some(&thread_id)
        || !record
            .get("metadata")
            .is_some_and(|metadata| quantum::scoped(metadata, &engagement, &workspace_path))
    {
        return Err("The authenticated thread belongs to a different scope.".into());
    }
    let state = quantum::read_limit(
        client
            .get(format!("{}/threads/{thread_id}/state", child.origin))
            .header("x-decepticon-desktop-auth", &child.auth_token)
            .send()
            .await
            .map_err(|_| "Could not read the authenticated checkpoint.")?,
        1_048_576,
    )
    .await?;
    let transcript = quantum::parse_transcript(state, &thread_id, &engagement, &workspace_path)?;
    if !child
        .sessions(&client)
        .await?
        .iter()
        .any(|session| session.thread_id == thread_id)
    {
        return Err("The selected session changed during the read.".into());
    }
    Ok(transcript)
}

#[tauri::command]
pub(crate) async fn owned_start_planning(
    message: String,
    thread_id: Option<String>,
    runtime: State<'_, OwnedRuntime>,
) -> Result<OwnedRun, String> {
    let message = message.trim();
    if message.is_empty() || message.len() > 16_384 {
        return Err("Enter a planning message of at most 16 KiB.".into());
    }
    let mut slot = runtime.child.lock().await;
    let child = slot
        .as_mut()
        .ok_or("Connect a scoped local Quantum process first.")?;
    child
        .start_planning(&local_client()?, message, thread_id.as_deref())
        .await
}

#[tauri::command]
pub(crate) async fn owned_run_status(
    runtime: State<'_, OwnedRuntime>,
) -> Result<Option<OwnedRun>, String> {
    let mut slot = runtime.child.lock().await;
    let child = slot
        .as_mut()
        .ok_or("Connect a scoped local Quantum process first.")?;
    child.run_status(&local_client()?).await
}

impl OwnedChild {
    async fn cancel_run(&mut self, client: &Client) -> Result<OwnedRun, String> {
        let ticket = self
            .run_status(client)
            .await?
            .filter(OwnedRun::active)
            .ok_or("There is no active local run to cancel.")?;
        if ticket.status == "cancel_requested" {
            return Ok(ticket);
        }
        let response = client
            .post(format!(
                "{}/threads/{}/runs/{}/cancel?action=rollback",
                self.origin, ticket.thread_id, ticket.run_id
            ))
            .header("x-decepticon-desktop-auth", &self.auth_token)
            .send()
            .await
            .map_err(|_| "Could not cancel the local run.")?;
        if response.status() != reqwest::StatusCode::ACCEPTED {
            return Err(format!(
                "Local run cancellation returned HTTP {}.",
                response.status()
            ));
        }
        let mut requested = ticket;
        requested.status = "cancel_requested".into();
        self.active_run = Some(requested);
        self.run_status(client)
            .await?
            .ok_or_else(|| "The cancelled run is unavailable.".into())
    }
}

#[tauri::command]
pub(crate) async fn owned_cancel_run(runtime: State<'_, OwnedRuntime>) -> Result<OwnedRun, String> {
    let mut slot = runtime.child.lock().await;
    let child = slot
        .as_mut()
        .ok_or("Connect a scoped local Quantum process first.")?;
    child.cancel_run(&local_client()?).await
}

#[tauri::command]
pub(crate) async fn owned_status(runtime: State<'_, OwnedRuntime>) -> Result<OwnedStatus, String> {
    let mut slot = runtime.child.lock().await;
    if let Some(child) = slot.as_mut() {
        if let Some(status) = child.status_snapshot()? {
            return Ok(status);
        }
        *slot = None;
    }
    Ok(OwnedStatus {
        state: "unavailable",
        detail: "Start a scoped local Quantum process to read its sessions.",
        engagement: None,
        workspace_path: None,
        run: None,
    })
}

#[tauri::command]
pub(crate) async fn owned_disconnect(runtime: State<'_, OwnedRuntime>) -> Result<(), String> {
    let mut slot = runtime.child.lock().await;
    if let Some(child) = slot.as_mut()
        && child
            .run_status(&local_client()?)
            .await?
            .is_some_and(|run| run.active())
    {
        return Err("Cancel or finish the current run before changing scope.".into());
    }
    *slot = None;
    Ok(())
}

#[tauri::command]
pub(crate) async fn owned_forget_exited(runtime: State<'_, OwnedRuntime>) -> Result<(), String> {
    let mut slot = runtime.child.lock().await;
    let Some(child) = slot.as_mut() else {
        return Ok(());
    };
    match child.child.try_wait() {
        Ok(Some(_)) => {
            *slot = None;
            Ok(())
        }
        Ok(None) => {
            Err("The local Quantum process is still running; its run state is unknown.".into())
        }
        Err(_) => Err("Could not verify that the local Quantum process exited.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signed_page() -> (Vec<u8>, [u8; 32], String, String) {
        let key = [7; 32];
        let nonce = Uuid::new_v4().to_string();
        let generation = Uuid::new_v4().to_string();
        let page = OwnedSessionPage {
            schema_version: 1,
            nonce: nonce.clone(),
            generation: generation.clone(),
            engagement: "review".into(),
            workspace_path: "/workspace".into(),
            offset: 0,
            rows: vec![OwnedSessionRow {
                thread_id: Uuid::new_v4().to_string(),
                assistant_id: "decepticon".into(),
                updated_at: "2026-12-15T00:00:00Z".into(),
                status: "idle".into(),
            }],
            next_offset: None,
        };
        let mut mac = HmacSha256::new_from_slice(&key).unwrap();
        mac.update(&serde_json::to_vec(&page).unwrap());
        let envelope = serde_json::json!({
            "page": page,
            "mac": HEXLOWER.encode(&mac.finalize().into_bytes())
        });
        (
            serde_json::to_vec(&envelope).unwrap(),
            key,
            nonce,
            generation,
        )
    }

    #[test]
    fn verifies_a_matching_page_and_rejects_replay_or_tampering() {
        let (body, key, nonce, generation) = signed_page();
        let expected = ExpectedPage {
            nonce: &nonce,
            generation: &generation,
            engagement: "review",
            workspace_path: "/workspace",
            offset: 0,
        };
        assert_eq!(verify_page(&body, &key, &expected).unwrap().len(), 1);
        assert!(verify_page(&body, &[8; 32], &expected).is_err());
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    nonce: &Uuid::new_v4().to_string(),
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    generation: &Uuid::new_v4().to_string(),
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    engagement: "other",
                    ..expected
                }
            )
            .is_err()
        );
        assert!(
            verify_page(
                &body,
                &key,
                &ExpectedPage {
                    workspace_path: "/workspace/review",
                    ..expected
                }
            )
            .is_err()
        );
        let mut changed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        changed["page"]["rows"][0]["status"] = "busy".into();
        assert!(verify_page(&serde_json::to_vec(&changed).unwrap(), &key, &expected).is_err());
        assert!(verify_page(&body[..body.len() - 1], &key, &expected).is_err());
        assert!(verify_page(&vec![b' '; MAX_PAGE_BYTES + 1], &key, &expected).is_err());
    }

    #[tokio::test]
    #[ignore = "requires DECEPTICON_DESKTOP_SERVER_BIN and an inert local model configuration"]
    async fn starts_a_real_child_and_reads_its_signed_session() {
        let mut child = spawn_child("local-review".into(), "/workspace".into()).unwrap();
        let client = local_client().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(
                matches!(child.child.try_wait(), Ok(None)),
                "desktop server exited during startup"
            );
            if client
                .get(format!("{}/ok", child.origin))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            assert!(Instant::now() < deadline, "desktop server did not start");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(child.sessions(&client).await.unwrap().is_empty());
        let thread_id = Uuid::new_v4().to_string();
        let response = client
            .post(format!("{}/threads", child.origin))
            .header("x-decepticon-desktop-auth", &child.auth_token)
            .json(&json!({
                "thread_id": thread_id,
                "metadata": {
                    "engagement_name": "local-review",
                    "workspace_path": "/workspace",
                    "assistantId": "decepticon"
                }
            }))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let sessions = child.sessions(&client).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].thread_id, thread_id);
        assert!(child.generation.is_some());
        let run = child
            .start_planning(&client, "Prepare an authorized review plan", None)
            .await
            .unwrap();
        assert!(Uuid::parse_str(&run.run_id).is_ok());
        assert_eq!(run.assistant_id, "soundwave");
        assert_eq!(run.thread_id, child.active_run.as_ref().unwrap().thread_id);
        let expect_mock_success =
            std::env::var("DECEPTICON_TEST_MODEL_MODE").as_deref() == Ok("success_then_slow");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let state = child.run_status(&client).await.unwrap().unwrap();
            if !state.active() {
                assert_eq!(
                    state.status,
                    if expect_mock_success {
                        "success"
                    } else {
                        "error"
                    }
                );
                break;
            }
            assert!(Instant::now() < deadline, "inert model run remained active");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if expect_mock_success {
            let second = child
                .start_planning(&client, "Prepare another review plan", None)
                .await
                .unwrap();
            assert!(second.active());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = child.run_status(&client).await.unwrap().unwrap().status;
                if status == "running" {
                    break;
                }
                assert_eq!(status, "pending");
                assert!(Instant::now() < deadline, "second run did not start");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let cancelled = child.cancel_run(&client).await.unwrap();
            assert!(matches!(
                cancelled.status.as_str(),
                "cancel_requested" | "rolled_back"
            ));
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = child.run_status(&client).await.unwrap().unwrap().status;
                if status == "rolled_back" {
                    break;
                }
                assert_eq!(status, "cancel_requested");
                assert!(Instant::now() < deadline, "rollback did not remove the run");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let snapshot = child.status_snapshot().unwrap().unwrap();
        assert_eq!(snapshot.state, "authenticated");
        assert_eq!(snapshot.engagement.as_deref(), Some("local-review"));
        assert_eq!(snapshot.workspace_path.as_deref(), Some("/workspace"));
        let last_run_id = child.active_run.as_ref().unwrap().run_id.clone();
        assert_eq!(snapshot.run.as_ref().unwrap().run_id, last_run_id);
        child.child.kill().unwrap();
        child.child.wait().unwrap();
        let exited = child.status_snapshot().unwrap().unwrap();
        assert_eq!(exited.state, "unavailable");
        assert_eq!(exited.run.as_ref().unwrap().run_id, last_run_id);
    }
}
