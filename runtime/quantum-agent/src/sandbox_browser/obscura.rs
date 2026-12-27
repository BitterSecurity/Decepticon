//! One Obscura browser for each workspace, driven over MCP on loopback.
//!
//! Its process, port and random token are kept in `.browser/obscura`, readable
//! by the owner only. A dead or unhealthy browser is replaced. Obscura's own
//! block on private addresses is off, because targets in scope can be private;
//! the sandbox's network policy decides what it may reach.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::{Client, redirect::Policy};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, sleep};
use unicode_general_category::{GeneralCategory as Category, get_general_category};
use uuid::Uuid;

use super::actions::{timeout, tool_call};
use super::contract::{ACTIONS, Artifact, Outcome, Request};
use super::{Fault, invalid_request};
use crate::python_json::{dumps_ascii, loads, loads_bytes, prefix, text};
use crate::python_tool::{now_seconds, truthy, type_name};
use crate::sandbox_server::decode_base64_lenient;
use crate::sandbox_server::process::{
    close_other_files, return_code, start_new_session, utf8_locale,
};

const BINARY_VARIABLE: &str = "DECEPTICON_OBSCURA_BIN";
const PROXY_VARIABLES: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];
const START_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_TIMEOUT: f64 = 60.0;
const MAX_TIMEOUT: f64 = 1e9;

fn crash(error: impl std::fmt::Display) -> Fault {
    Fault::Crash(error.to_string())
}

fn unavailable(message: impl Into<String>) -> Fault {
    Fault::Coded("provider_unavailable", message.into())
}

fn protocol_error(message: impl Into<String>) -> Fault {
    Fault::Coded("protocol_error", message.into())
}

fn private_dir(path: PathBuf) -> Result<PathBuf, Fault> {
    std::fs::create_dir_all(&path).map_err(crash)?;
    std::fs::set_permissions(&path, Permissions::from_mode(0o700)).map_err(crash)?;
    Ok(path)
}

/// Writes a file that only its owner can read, from its first byte on.
fn write_private(path: &Path, content: &str) -> Result<(), Fault> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(path).map_err(crash)?;
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(crash)?;
    file.write_all(content.as_bytes()).map_err(crash)
}

fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

/// Whether the process runs. One that exited but was not reaped does not.
fn is_alive(pid: Pid) -> bool {
    match test_kill_process(pid) {
        Err(Errno::SRCH) => return false,
        Err(Errno::PERM) => return true,
        Err(_) | Ok(()) => {}
    }
    let Ok(stat) = std::fs::read(format!("/proc/{}/stat", pid.as_raw_nonzero())) else {
        return true;
    };
    let stat = String::from_utf8_lossy(&stat);
    let fields = stat.rsplit_once(')').map_or("", |(_, fields)| fields);
    fields.split_whitespace().next() != Some("Z")
}

fn process_of(state: &Value) -> Option<Pid> {
    let pid = state.get("pid")?.as_i64()?;
    // Zero and negative numbers would name whole process groups.
    i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .and_then(Pid::from_raw)
}

/// Ends the browser with everything it started: first politely, then not.
async fn kill(state: &Value) -> Result<(), Fault> {
    let Some(pid) = process_of(state).filter(|pid| is_alive(*pid)) else {
        return Ok(());
    };
    signal_group(pid, Signal::TERM)?;
    for _ in 0..25 {
        if !is_alive(pid) {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    signal_group(pid, Signal::KILL)
}

fn signal_group(pid: Pid, signal: Signal) -> Result<(), Fault> {
    match kill_process_group(pid, signal) {
        Ok(()) | Err(Errno::SRCH | Errno::PERM) => Ok(()),
        Err(error) => Err(crash(error)),
    }
}

/// A message like the one `urllib` gives.
fn transport_message(error: &reqwest::Error) -> String {
    if error.is_connect() {
        return "<urlopen error [Errno 111] Connection refused>".into();
    }
    if error.is_timeout() {
        return "timed out".into();
    }
    "Remote end closed connection without response".into()
}

fn transport_error(method: &str, message: impl std::fmt::Display) -> Fault {
    Fault::Coded(
        "transport_error",
        format!("obscura mcp {method}: {message}"),
    )
}

/// The base64 content of an artifact.
fn blob(value: &Value) -> Result<Vec<u8>, Fault> {
    let encoded = value.as_str().ok_or_else(|| {
        unavailable(format!(
            "argument should be a bytes-like object or ASCII string, not '{}'",
            type_name(value)
        ))
    })?;
    decode_base64_lenient(encoded).ok_or_else(|| crash("artifact is not base64"))
}

/// Python `str.isalnum()`.
fn is_alphanumeric(text: &str) -> bool {
    use Category::{
        DecimalNumber, LetterNumber, LowercaseLetter, ModifierLetter, OtherLetter, OtherNumber,
        TitlecaseLetter, UppercaseLetter,
    };
    !text.is_empty()
        && text.chars().all(|ch| {
            matches!(
                get_general_category(ch),
                DecimalNumber
                    | LetterNumber
                    | OtherNumber
                    | LowercaseLetter
                    | ModifierLetter
                    | OtherLetter
                    | TitlecaseLetter
                    | UppercaseLetter
            )
        })
}

pub(super) struct Obscura {
    workspace: PathBuf,
    state_dir: PathBuf,
    /// Replaces the lookup of the program and its environment in tests.
    pub(super) binary: Option<PathBuf>,
    pub(super) proxy: Option<String>,
    pub(super) start_timeout: Duration,
    rpc_id: u64,
}

fn configured_binary() -> Option<PathBuf> {
    let configured = std::env::var_os(BINARY_VARIABLE).filter(|path| !path.is_empty());
    configured.map(PathBuf::from).or_else(|| {
        let search = std::env::var_os("PATH")?;
        std::env::split_paths(&search)
            .map(|folder| folder.join("obscura"))
            .find(|path| {
                path.metadata()
                    .is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
            })
    })
}

impl Obscura {
    pub(super) fn new(workspace: &Path) -> Self {
        let proxy = PROXY_VARIABLES
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|proxy| !proxy.is_empty());
        Self {
            state_dir: workspace.join(".browser/obscura"),
            workspace: workspace.into(),
            binary: configured_binary(),
            proxy,
            start_timeout: START_TIMEOUT,
            rpc_id: 0,
        }
    }

    fn state_file(&self) -> PathBuf {
        self.state_dir.join("server.json")
    }

    /// Waits for other runs in this workspace. The lock ends with the file.
    fn lock(&self) -> Result<File, Fault> {
        private_dir(self.state_dir.clone())?;
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join(".lock"))
            .map_err(crash)?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).map_err(crash)?;
        Ok(lock)
    }

    fn read_state(&self) -> Option<Value> {
        let raw = std::fs::read_to_string(self.state_file()).ok()?;
        loads(&raw).ok().filter(Value::is_object)
    }

    async fn healthy(&mut self, state: &Value) -> Result<bool, Fault> {
        if !process_of(state).is_some_and(is_alive) {
            return Ok(false);
        }
        match self.rpc(state, "tools/list", json!({}), 5.0).await {
            Ok(_) => Ok(true),
            Err(Fault::Coded(..)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn spawn(&self, port: u16, token: &str) -> Result<Child, Fault> {
        let binary = self.binary.as_ref().filter(|path| path.exists());
        let binary = binary.ok_or_else(|| {
            unavailable(
                "obscura binary not installed in the sandbox image (INSTALL_OBSCURA=false?)",
            )
        })?;
        let profile = private_dir(self.state_dir.join("profile"))?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.state_dir.join("server.log"))
            .map_err(crash)?;
        log.set_permissions(Permissions::from_mode(0o600))
            .map_err(crash)?;
        let mut command = Command::new(binary);
        command
            .args(["mcp", "--http", "--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .envs(utf8_locale(|name| std::env::var_os(name)))
            .env("OBSCURA_MCP_TOKEN", token)
            .env("OBSCURA_ALLOW_PRIVATE_NETWORK", "1")
            .env("OBSCURA_STORAGE_DIR", profile)
            .current_dir(&self.state_dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(crash)?)
            .stderr(log);
        if let Some(proxy) = &self.proxy {
            command.args(["--proxy", proxy]);
        }
        close_other_files(&mut command);
        start_new_session(&mut command);
        command.spawn().map_err(crash)
    }

    /// Waits until the new browser answers, and stops it if it does not.
    async fn await_start(&mut self, child: &mut Child, state: &Value) -> Result<(), Fault> {
        let log = self.state_dir.join("server.log");
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "decepticon", "version": "1"},
        });
        let deadline = Instant::now() + self.start_timeout;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().map_err(crash)? {
                return Err(unavailable(format!(
                    "obscura mcp exited with {}; see {}",
                    return_code(status),
                    log.display()
                )));
            }
            match self.rpc(state, "initialize", hello.clone(), 2.0).await {
                Ok(_) => return Ok(()),
                Err(Fault::Coded(..)) => sleep(Duration::from_millis(200)).await,
                Err(error) => return Err(error),
            }
        }
        kill(state).await?;
        Err(unavailable(format!(
            "obscura mcp did not start; see {}",
            log.display()
        )))
    }

    async fn start(&mut self) -> Result<Value, Fault> {
        let port = free_port().map_err(crash)?;
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut child = self.spawn(port, &token)?;
        let state = json!({
            "pid": child.id(), "port": port, "token": token, "started_at": now_seconds(),
        });
        self.await_start(&mut child, &state).await?;
        let pending = self.state_dir.join("server.tmp");
        write_private(&pending, &dumps_ascii(&state))?;
        std::fs::rename(&pending, self.state_file()).map_err(crash)?;
        Ok(state)
    }

    async fn ensure(&mut self) -> Result<Value, Fault> {
        if let Some(state) = self.read_state().filter(truthy) {
            if self.healthy(&state).await? {
                return Ok(state);
            }
            kill(&state).await?;
        }
        self.start().await
    }

    pub(super) async fn shutdown(&self) -> Result<(), Fault> {
        let _lock = self.lock()?;
        if let Some(state) = self.read_state() {
            kill(&state).await?;
        }
        match std::fs::remove_file(self.state_file()) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(crash(error)),
            _ => Ok(()),
        }
    }

    /// One MCP call. Neither a proxy nor a redirect is followed, so the token
    /// stays on loopback.
    async fn rpc(
        &mut self,
        state: &Value,
        method: &str,
        params: Value,
        timeout: f64,
    ) -> Result<Map<String, Value>, Fault> {
        self.rpc_id += 1;
        let port = state.get("port").ok_or_else(|| crash("'port'"))?;
        let token = state.get("token").ok_or_else(|| crash("'token'"))?;
        let body = json!({
            "jsonrpc": "2.0", "id": self.rpc_id, "method": method, "params": params,
        });
        let port = port.as_u64().and_then(|port| u16::try_from(port).ok());
        let port = port.ok_or_else(|| transport_error(method, "invalid port"))?;
        let limit = Duration::from_secs_f64(timeout.clamp(0.0, MAX_TIMEOUT));
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(limit)
            .read_timeout(limit)
            .build()
            .map_err(crash)?;
        let response = client
            .post(format!("http://127.0.0.1:{port}/mcp"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {}", text(token)))
            .body(dumps_ascii(&body))
            .send()
            .await
            .map_err(|error| transport_error(method, transport_message(&error)))?;
        let status = response.status();
        if !status.is_success() {
            let reason = status.canonical_reason().unwrap_or_default();
            let message = format!("HTTP Error {}: {reason}", status.as_u16());
            return Err(transport_error(method, message));
        }
        let reply = response.bytes().await;
        let reply = reply.map_err(|error| transport_error(method, transport_message(&error)))?;
        let reply = loads_bytes(&reply).map_err(|error| transport_error(method, error))?;
        rpc_result(reply)
    }

    pub(super) async fn invoke(&mut self, request: &Request) -> Result<Outcome, Fault> {
        let (action, args) = (request.action.as_str(), &request.args);
        if action == "capabilities" {
            return Ok(Outcome::text(dumps_ascii(&json!(ACTIONS.as_slice()))));
        }
        let _lock = self.lock()?;
        let state = self.ensure().await?;
        match action {
            "storage_export" => self.storage_export(&state, args).await,
            "storage_import" => self.storage_import(&state, args).await,
            _ => {
                let (tool, arguments) = tool_call(action, args)?;
                let limit = timeout(args)?;
                self.call(&state, action, tool, json!(arguments), limit)
                    .await
            }
        }
    }

    async fn call(
        &mut self,
        state: &Value,
        action: &str,
        tool: &str,
        arguments: Value,
        timeout: f64,
    ) -> Result<Outcome, Fault> {
        let params = json!({"name": tool, "arguments": arguments});
        let result = self.rpc(state, "tools/call", params, timeout).await?;
        let mut texts = Vec::new();
        let mut artifacts = Vec::new();
        let content = result.get("content").and_then(Value::as_array);
        for item in content.into_iter().flatten().filter_map(Value::as_object) {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => texts.push(item.get("text").map(text).unwrap_or_default()),
                Some("image") => {
                    if let Some(data) = item.get("data").filter(|data| truthy(data)) {
                        artifacts.push(self.write_artifact(action, data, item, "image/png")?);
                    }
                }
                Some("resource") => {
                    let Some(resource) = item.get("resource").and_then(Value::as_object) else {
                        continue;
                    };
                    let given = |name| resource.get(name).filter(|value| truthy(value));
                    if let Some(data) = given("blob") {
                        let default = "application/octet-stream";
                        artifacts.push(self.write_artifact(action, data, resource, default)?);
                    } else if let Some(content) = given("text") {
                        texts.push(text(content));
                    }
                }
                _ => {}
            }
        }
        let text = texts.join("\n");
        if !result.get("isError").is_some_and(truthy) {
            return Ok(Outcome { text, artifacts });
        }
        let message = if text.is_empty() {
            "action failed".into()
        } else {
            text
        };
        Err(Fault::Coded("action_failed", message))
    }

    fn write_artifact(
        &self,
        action: &str,
        data: &Value,
        item: &Map<String, Value>,
        default_type: &str,
    ) -> Result<Artifact, Fault> {
        let content = blob(data)?;
        let mime_type = item
            .get("mimeType")
            .cloned()
            .unwrap_or_else(|| json!(default_type));
        let extension = match mime_type.as_str() {
            Some("image/png") => "png",
            Some("application/pdf") => "pdf",
            _ => "bin",
        };
        let sha256 = format!("{:x}", Sha256::digest(&content));
        let folder = self.workspace.join("evidence/browser");
        std::fs::create_dir_all(&folder).map_err(crash)?;
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
        let path = folder.join(format!("{stamp}-{action}-{}.{extension}", &sha256[..12]));
        std::fs::write(&path, &content).map_err(crash)?;
        Ok(Artifact {
            kind: action.into(),
            path: path.to_string_lossy().into_owned(),
            mime_type,
            sha256,
            bytes: content.len(),
        })
    }

    /// File of a saved cookie and storage state. Its name cannot hold a path.
    fn storage_path(&self, args: &Map<String, Value>) -> Result<PathBuf, Fault> {
        let name = args.get("name").filter(|name| truthy(name));
        let name = name.map_or_else(|| "default".into(), text);
        if !is_alphanumeric(&name.replace(['-', '_'], "")) || name.chars().count() > 64 {
            return Err(invalid_request("storage name must be [A-Za-z0-9_-]{1,64}"));
        }
        let folder = private_dir(self.workspace.join(".browser/storage"))?;
        Ok(folder.join(format!("{name}.json")))
    }

    async fn storage_export(
        &mut self,
        state: &Value,
        args: &Map<String, Value>,
    ) -> Result<Outcome, Fault> {
        let tool = "browser_storage_state";
        let exported = self
            .call(state, "storage_export", tool, json!({}), DEFAULT_TIMEOUT)
            .await?;
        let saved = loads(&exported.text)
            .map_err(|error| protocol_error(format!("storage state is not JSON: {error}")))?;
        let path = self.storage_path(args)?;
        write_private(&path, &dumps_ascii(&saved))?;
        let cookies = saved.get("cookies").and_then(Value::as_array).map(Vec::len);
        let keys = saved.as_object().map(|saved| {
            let mut keys: Vec<_> = saved.keys().collect();
            keys.sort();
            keys
        });
        Ok(Outcome::text(dumps_ascii(&json!({
            "saved_to": path.to_string_lossy(), "cookies": cookies, "keys": keys,
        }))))
    }

    async fn storage_import(
        &mut self,
        state: &Value,
        args: &Map<String, Value>,
    ) -> Result<Outcome, Fault> {
        let path = self.storage_path(args)?;
        let shown = path.to_string_lossy();
        let unreadable =
            |error: String| invalid_request(format!("cannot read saved state {shown}: {error}"));
        let mut raw = Vec::new();
        File::open(&path)
            .and_then(|mut file| file.read_to_end(&mut raw))
            .map_err(|error| match error.kind() {
                ErrorKind::NotFound => {
                    unreadable(format!("[Errno 2] No such file or directory: '{shown}'"))
                }
                _ => unreadable(error.to_string()),
            })?;
        let raw = String::from_utf8(raw).map_err(|error| unreadable(error.to_string()))?;
        let saved = loads(&raw).map_err(|error| unreadable(error.to_string()))?;
        let (tool, arguments) = ("browser_set_storage_state", json!({"state": saved}));
        self.call(state, "storage_import", tool, arguments, DEFAULT_TIMEOUT)
            .await
    }
}

fn rpc_result(reply: Value) -> Result<Map<String, Value>, Fault> {
    let Value::Object(mut reply) = reply else {
        return Err(protocol_error("obscura mcp returned a non-object"));
    };
    if let Some(error) = reply.get("error").filter(|error| truthy(error)) {
        let shown = prefix(&json!(dumps_ascii(error)), 2000)
            .map_err(|error| crash(format!("{error:?}")))?;
        return Err(protocol_error(text(&shown)));
    }
    Ok(match reply.remove("result") {
        Some(Value::Object(result)) => result,
        _ => Map::new(),
    })
}
