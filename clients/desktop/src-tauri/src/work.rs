use std::{path::PathBuf, process::Stdio, time::Duration};

use reqwest::{Client, Method, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tauri::State;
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
}

struct OwnedChild {
    child: Child,
    port: u16,
    token: String,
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
        }
    }

    async fn start(&self) -> Result<OwnedChild, String> {
        std::fs::create_dir_all(&self.home).map_err(|_| "Cannot create private work directory")?;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|_| "Cannot create local work secret")?;
        let mut child = Command::new(&self.binary)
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
