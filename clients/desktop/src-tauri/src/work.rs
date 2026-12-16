use data_encoding::HEXLOWER;
use reqwest::{Client, Method, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use tauri::State;
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_RESPONSE_BYTES: usize = 6 * 1_048_576 + 1_024;
const STARTUP_LINE_BYTES: usize = 32;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const PARENT_FRAME: &[u8; 8] = b"DCPTW1!\n";

#[derive(Default)]
pub(crate) struct WorkRuntime {
    child: Mutex<Option<OwnedWorkChild>>,
    binary: Option<PathBuf>,
}

struct OwnedWorkChild {
    child: Child,
    parent_pipe: Option<ChildStdin>,
    origin: String,
    token: String,
}

impl Drop for OwnedWorkChild {
    fn drop(&mut self) {
        self.parent_pipe.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Startup {
    port: u16,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorView {
    code: String,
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

fn announced_port(mut stdout: impl Read) -> Result<u16, String> {
    let mut bytes = Vec::with_capacity(STARTUP_LINE_BYTES);
    loop {
        let mut next = [0u8; 1];
        match stdout.read(&mut next) {
            Ok(0) => return Err("The work server ended before announcing its port.".into()),
            Ok(_) if next[0] == b'\n' => break,
            Ok(_) if bytes.len() < STARTUP_LINE_BYTES => bytes.push(next[0]),
            Ok(_) => return Err("The work server announcement is too large.".into()),
            Err(_) => return Err("The work server announcement could not be read.".into()),
        }
    }
    let announcement: Startup =
        serde_json::from_slice(&bytes).map_err(|_| "The work server announcement is invalid.")?;
    if announcement.port == 0 {
        return Err("The work server announced an invalid port.".into());
    }
    Ok(announcement.port)
}

fn complete_bootstrap(child: &mut Child, secret: &[u8; 32]) -> Result<u16, String> {
    let stdin = child
        .stdin
        .as_mut()
        .ok_or("The work server bootstrap channel is unavailable.")?;
    let mut frame = [0u8; 40];
    frame[..32].copy_from_slice(secret);
    frame[32..].copy_from_slice(PARENT_FRAME);
    stdin
        .write_all(&frame)
        .map_err(|_| "Could not deliver the work service secret.")?;
    let stdout: ChildStdout = child
        .stdout
        .take()
        .ok_or("The work server startup channel is unavailable.")?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(announced_port(stdout));
    });
    let port = receive
        .recv_timeout(STARTUP_TIMEOUT)
        .map_err(|_| "The work server did not announce a port in time.")??;
    if child
        .try_wait()
        .map_err(|_| "Could not inspect the work server process.")?
        .is_some()
    {
        return Err("The work server exited during startup.".into());
    }
    Ok(port)
}

fn spawn_work_server(path: &Path, bundled: Option<&Path>) -> Result<OwnedWorkChild, String> {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|_| "Could not generate a work service secret.")?;
    let mut child = Command::new(work_server_binary(bundled)?)
        .arg("--home")
        .arg(path)
        .args(["--port", "0", "--watch-parent-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start the local work server.")?;
    let port = match complete_bootstrap(&mut child, &secret) {
        Ok(port) => port,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let parent_pipe = match child.stdin.take() {
        Some(pipe) => pipe,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The work server parent channel is unavailable.".into());
        }
    };
    Ok(OwnedWorkChild {
        child,
        parent_pipe: Some(parent_pipe),
        origin: format!("http://127.0.0.1:{port}"),
        token: HEXLOWER.encode(&secret),
    })
}

fn local_client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "Could not initialize the local work client.".into())
}

async fn bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "The work service response failed.")?
    {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err("The work service response is too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl WorkRuntime {
    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        route: String,
        body: Option<serde_json::Value>,
    ) -> Result<T, String> {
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
            let path = home()?;
            let binary = self.binary.clone();
            *slot = Some(
                tokio::task::spawn_blocking(move || spawn_work_server(&path, binary.as_deref()))
                    .await
                    .map_err(|_| "Could not finish work server startup.")??,
            );
        }
        let owned = slot.as_mut().ok_or("The work server is unavailable.")?;
        let client = local_client()?;
        let mut request = client
            .request(method, format!("{}{}", owned.origin, route))
            .header("x-decepticon-work-auth", &owned.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| "The work server request failed; retry only after checking work state.")?;
        let status = response.status();
        let bytes = bounded_body(response).await?;
        if !status.is_success() {
            let code = serde_json::from_slice::<ErrorView>(&bytes)
                .map(|error| match error.code.as_str() {
                    "invalid_input" | "request_conflict" | "needs_attention" | "storage_error"
                    | "invalid_page" | "not_found" | "unauthorized" | "body_too_large" => {
                        error.code
                    }
                    _ => "unknown_error".into(),
                })
                .unwrap_or_else(|_| "unknown_error".into());
            return Err(format!("The work server returned {status}: {code}."));
        }
        serde_json::from_slice(&bytes).map_err(|_| "The work server response was invalid.".into())
    }
}

impl WorkRuntime {
    pub(crate) fn with_resource(binary: PathBuf) -> Self {
        Self {
            child: Mutex::new(None),
            binary: Some(binary),
        }
    }
}

fn work_route(id: &str, suffix: &str) -> Result<String, String> {
    let uuid = id.strip_prefix("work-").ok_or("Invalid work ID.")?;
    let parsed = Uuid::parse_str(uuid).map_err(|_| "Invalid work ID.")?;
    if parsed.to_string() != uuid {
        return Err("Invalid work ID.".into());
    }
    Ok(format!("/v1/works/{id}{suffix}"))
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
            "/v1/works".into(),
            Some(serde_json::json!({ "request_id": request_id, "first_message": first_message })),
        )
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
    runtime
        .request(
            Method::GET,
            format!("/v1/works?offset={offset}&limit={limit}"),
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
        .request(Method::GET, work_route(&id, "")?, None)
        .await
}

#[tauri::command]
pub(crate) async fn work_first_message(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<FirstMessageView, String> {
    runtime
        .request(Method::GET, work_route(&id, "/first-message")?, None)
        .await
}

#[tauri::command]
pub(crate) async fn work_provision(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<WorkView, String> {
    runtime
        .request(Method::POST, work_route(&id, "/provision")?, None)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn startup_rejects_zero_port_and_extra_fields() {
        assert_eq!(announced_port(&b"{\"port\":43120}\n"[..]).unwrap(), 43120);
        assert!(announced_port(&b"{\"port\":0}\n"[..]).is_err());
        assert!(announced_port(&b"{\"port\":43120,\"token\":\"x\"}\n"[..]).is_err());
        assert!(announced_port(&b"{\"port\":43120"[..]).is_err());
        assert!(announced_port(&[b'x'; STARTUP_LINE_BYTES + 1][..]).is_err());
    }

    #[test]
    fn work_route_rejects_url_metacharacters() {
        assert!(work_route("work-550e8400-e29b-41d4-a716-446655440000", "").is_ok());
        assert!(work_route("work-550e8400-e29b-41d4-a716-446655440000/../", "").is_err());
        assert!(work_route("work-550E8400-e29b-41d4-a716-446655440000", "").is_err());
    }

    #[tokio::test]
    #[ignore = "set DECEPTICON_WORK_SERVER_BIN to the built work_server binary"]
    async fn real_child_keeps_secret_private_and_recovers_work() {
        assert!(std::env::var_os("DECEPTICON_WORK_SERVER_BIN").is_some());
        let path = std::env::temp_dir().join(format!("decepticon-tauri-work-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let owned = spawn_work_server(&path, None).unwrap();
        let origin = owned.origin.clone();
        let client = local_client().unwrap();
        let denied = client
            .get(format!("{origin}/v1/works"))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        let runtime = WorkRuntime {
            child: Mutex::new(Some(owned)),
            binary: None,
        };
        let created: WorkView = runtime
            .request(
                Method::POST,
                "/v1/works".into(),
                Some(
                    serde_json::json!({"request_id":"first", "first_message":"Assess example.com"}),
                ),
            )
            .await
            .unwrap();
        assert_eq!(created.state, WorkState::Provisioning);
        let recovered: WorkView = runtime
            .request(Method::GET, work_route(&created.id, "").unwrap(), None)
            .await
            .unwrap();
        assert_eq!(recovered, created);
        drop(runtime);
        let owned = spawn_work_server(&path, None).unwrap();
        let restarted = WorkRuntime {
            child: Mutex::new(Some(owned)),
            binary: None,
        };
        let after_restart: WorkView = restarted
            .request(Method::GET, work_route(&created.id, "").unwrap(), None)
            .await
            .unwrap();
        assert_eq!(after_restart, created);
        drop(restarted);

        let mut watched = spawn_work_server(&path, None).unwrap();
        watched.parent_pipe.take();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = watched.child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "work server failed after parent pipe closed"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "work server survived its parent pipe"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(watched);
        drop(spawn_work_server(&path, None).unwrap());
        std::fs::remove_dir_all(&path).unwrap();
    }
}
