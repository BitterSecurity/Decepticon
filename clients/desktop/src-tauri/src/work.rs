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
const ATTACH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
// Two 1 MiB turn strings can expand sixfold as JSON escapes.
const MAX_RESPONSE_BYTES: usize = 16 * 1_048_576;

pub(crate) struct WorkRuntime {
    binary: PathBuf,
    home: PathBuf,
    client: Client,
    connection: Mutex<Option<Connection>>,
}

enum Connection {
    Owned(OwnedChild),
    Attached(Client),
}

struct OwnedChild {
    child: Child,
    port: u16,
    token: String,
}

struct StartupGuard(Option<Connection>);

impl StartupGuard {
    fn owned_mut(&mut self) -> &mut OwnedChild {
        match self.0.as_mut().expect("startup child") {
            Connection::Owned(owned) => owned,
            Connection::Attached(_) => unreachable!("startup owns a child"),
        }
    }

    fn connection(&self) -> &Connection {
        self.0.as_ref().expect("startup child")
    }

    async fn stop(&mut self) {
        let child = &mut self.owned_mut().child;
        let _ = child.start_kill();
        if child.wait().await.is_ok() {
            self.0 = None;
        }
    }

    fn finish(mut self) -> Connection {
        self.0.take().expect("startup child")
    }
}

impl Drop for StartupGuard {
    fn drop(&mut self) {
        if let Some(Connection::Owned(owned)) = self.0.as_mut() {
            let _ = owned.child.start_kill();
        }
    }
}

#[derive(Deserialize)]
struct Startup {
    port: u16,
}

#[derive(Deserialize)]
struct AttachEndpoint {
    endpoint: String,
}

struct RequestFailure {
    message: String,
    reset_connection: bool,
}

impl RequestFailure {
    fn disconnected(message: &str) -> Self {
        Self {
            message: message.into(),
            reset_connection: true,
        }
    }

    fn service(message: &str) -> Self {
        Self {
            message: message.into(),
            reset_connection: false,
        }
    }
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

#[derive(Serialize, Deserialize)]
pub(crate) struct IntakeStatusView {
    pub(crate) configured: bool,
}

#[derive(Deserialize)]
struct ExecutionIntentId {
    id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ExecutionEventView {
    sequence: u64,
    kind: String,
    created_at: String,
    content: serde_json::Value,
}

#[derive(Deserialize)]
struct ExecutionRunPage {
    status: String,
    events: Vec<ExecutionEventView>,
    next_after: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ExecutionRecordView {
    status: Option<String>,
    events: Vec<ExecutionEventView>,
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
            connection: Mutex::new(None),
        }
    }

    fn command(&self) -> Command {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut command = Command::new(&self.binary);
        // The service is a console program. Without this flag the windowed app
        // opens a console, and closing that console stops the service.
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }

    /// Run a one-shot service command for this home and return its output.
    pub(crate) async fn run_command(
        &self,
        flag: &str,
        input: &[u8],
        limit: Duration,
    ) -> Result<Vec<u8>, String> {
        let mut child = self
            .command()
            .arg(flag)
            .arg("--home")
            .arg(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "Cannot start the local work service")?;
        let mut stdin = child.stdin.take().ok_or("Missing work service input")?;
        let output = timeout(limit, async {
            stdin.write_all(input).await?;
            drop(stdin);
            child.wait_with_output().await
        })
        .await
        .map_err(|_| "The local work service did not finish in time")?
        .map_err(|_| "Cannot read the local work service reply")?;
        if !output.status.success() {
            return Err("The local work service could not complete this request".into());
        }
        Ok(output.stdout)
    }

    pub(crate) async fn intake_status(&self) -> Result<IntakeStatusView, String> {
        self.request(Method::GET, "/v1/intake-status", None).await
    }

    #[cfg(any(unix, windows))]
    async fn attach_client(&self) -> Option<Client> {
        let mut child = self
            .command()
            .arg("--attach-endpoint")
            .arg("--home")
            .arg(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let output = child.stdout.take()?;
        let (bytes, status) = timeout(Duration::from_secs(3), async {
            let mut bytes = Vec::new();
            output.take(513).read_to_end(&mut bytes).await.ok()?;
            if bytes.len() > 512 {
                return None;
            }
            let status = child.wait().await.ok()?;
            Some((bytes, status))
        })
        .await
        .ok()??;
        if !status.success() {
            return None;
        }
        let endpoint: AttachEndpoint = serde_json::from_slice(&bytes).ok()?;
        if endpoint.endpoint.is_empty() {
            return None;
        }
        let mut builder = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT);
        #[cfg(unix)]
        {
            builder = builder.unix_socket(endpoint.endpoint.as_str());
        }
        #[cfg(windows)]
        {
            builder = builder.windows_named_pipe(endpoint.endpoint.as_str());
        }
        builder.build().ok()
    }

    #[cfg(not(any(unix, windows)))]
    async fn attach_client(&self) -> Option<Client> {
        None
    }

    async fn connect_or_start(&self) -> Result<Connection, String> {
        std::fs::create_dir_all(&self.home).map_err(|_| "Cannot create private work directory")?;
        let attached = self.attach_client().await;
        if let Some(client) = attached.as_ref() {
            if self.probe(&Connection::Attached(client.clone())).await {
                return Ok(Connection::Attached(client.clone()));
            }
        }
        match self.start_owned(attached.as_ref()).await {
            Ok(owned) => Ok(owned),
            Err(error) => {
                if let Some(client) = attached {
                    for _ in 0..20 {
                        if self.probe(&Connection::Attached(client.clone())).await {
                            return Ok(Connection::Attached(client));
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
                Err(error)
            }
        }
    }

    async fn probe(&self, connection: &Connection) -> bool {
        timeout(
            ATTACH_PROBE_TIMEOUT,
            self.request_with(connection, Method::GET, "/v1/works?offset=0&limit=1", None),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|value| serde_json::from_value::<Vec<WorkView>>(value).ok())
        .is_some()
    }

    async fn start_owned(&self, attached: Option<&Client>) -> Result<Connection, String> {
        #[cfg(any(unix, windows))]
        if attached.is_none() {
            return Err("Protected local Work endpoint unavailable".into());
        }
        #[cfg(not(any(unix, windows)))]
        let _ = attached;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|_| "Cannot create local work secret")?;
        let child = self
            .command()
            .arg("--home")
            .arg(&self.home)
            .arg("--port")
            .arg("0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(cfg!(any(test, not(any(unix, windows)))))
            .spawn()
            .map_err(|_| "Cannot start local work service")?;
        let mut startup_guard = StartupGuard(Some(Connection::Owned(OwnedChild {
            child,
            port: 0,
            token: data_encoding::HEXLOWER.encode(&secret),
        })));
        let startup = async {
            let child = &mut startup_guard.owned_mut().child;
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
                return Err("Invalid local work service startup");
            }
            let startup: Startup =
                serde_json::from_str(&line).map_err(|_| "Invalid local work service startup")?;
            if startup.port == 0 {
                return Err("Invalid local work service port");
            }
            Ok(startup)
        }
        .await;
        let startup = match startup {
            Ok(startup) => startup,
            Err(error) => {
                startup_guard.stop().await;
                return Err(error.into());
            }
        };
        startup_guard.owned_mut().port = startup.port;
        let mut retries = 0;
        loop {
            match self
                .request_with(
                    startup_guard.connection(),
                    Method::GET,
                    "/v1/works?offset=0&limit=1",
                    None,
                )
                .await
            {
                Ok(_) => break,
                Err(error) if error.reset_connection && retries < 9 => {
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    startup_guard.stop().await;
                    return Err(error.message);
                }
            }
        }
        #[cfg(any(unix, windows))]
        {
            let client = attached.expect("checked protected endpoint");
            let mut ready = false;
            for _ in 0..20 {
                if self.probe(&Connection::Attached(client.clone())).await {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if !ready {
                startup_guard.stop().await;
                return Err("Protected local Work endpoint unavailable".into());
            }
        }
        Ok(startup_guard.finish())
    }

    async fn request_with(
        &self,
        connection: &Connection,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, RequestFailure> {
        let mut request = match connection {
            Connection::Owned(child) => self
                .client
                .request(method, format!("http://127.0.0.1:{}{path}", child.port))
                .header("x-decepticon-work-auth", &child.token),
            Connection::Attached(client) => {
                client.request(method, format!("http://localhost{path}"))
            }
        };
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| RequestFailure::disconnected("Local work service unavailable"))?;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(RequestFailure::disconnected(
                "Local work reply is too large",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| RequestFailure::disconnected("Cannot read local work reply"))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(RequestFailure::disconnected(
                    "Local work reply is too large",
                ));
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
            return Err(if code == "unauthorized" {
                RequestFailure::disconnected(guidance)
            } else {
                RequestFailure::service(guidance)
            });
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| RequestFailure::disconnected("Invalid local work reply"))
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, String> {
        let mut guard = self.connection.lock().await;
        let stopped = match guard.as_mut() {
            Some(Connection::Owned(owned)) => owned
                .child
                .try_wait()
                .map_err(|_| "Cannot inspect local work service")?
                .is_some(),
            Some(Connection::Attached(_)) => false,
            None => true,
        };
        if stopped {
            *guard = Some(self.connect_or_start().await?);
        }
        let value = match self
            .request_with(
                guard.as_ref().expect("connection selected"),
                method,
                path,
                body,
            )
            .await
        {
            Ok(value) => value,
            Err(error) => {
                if error.reset_connection {
                    *guard = None;
                }
                return Err(error.message);
            }
        };
        match serde_json::from_value(value) {
            Ok(parsed) => Ok(parsed),
            Err(_) => {
                *guard = None;
                Err("Invalid local work reply".into())
            }
        }
    }
}

fn valid_runtime_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn work_path(id: &str, suffix: &str) -> Result<String, String> {
    if !valid_runtime_id(id) {
        return Err("Invalid work identifier".into());
    }
    Ok(format!("/v1/works/{id}{suffix}"))
}

fn missing_work(message: &str) -> bool {
    message.starts_with("This work could not be found")
}

fn empty_execution_record() -> ExecutionRecordView {
    ExecutionRecordView {
        status: None,
        events: Vec::new(),
    }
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

#[tauri::command]
pub(crate) async fn work_execution_record(
    runtime: State<'_, WorkRuntime>,
    id: String,
) -> Result<ExecutionRecordView, String> {
    read_execution_record(&runtime, &id).await
}

async fn absent_execution_record(
    runtime: &WorkRuntime,
    id: &str,
) -> Result<ExecutionRecordView, String> {
    // Both absence endpoints use 404 for a missing Work too. Only an existing
    // Work may report that execution has not started.
    runtime
        .request::<WorkView>(Method::GET, &work_path(id, "")?, None)
        .await?;
    Ok(empty_execution_record())
}

async fn read_execution_record(
    runtime: &WorkRuntime,
    id: &str,
) -> Result<ExecutionRecordView, String> {
    let intent = match runtime
        .request::<ExecutionIntentId>(
            Method::GET,
            &work_path(id, "/execution-intents/current")?,
            None,
        )
        .await
    {
        Ok(intent) if valid_runtime_id(&intent.id) => intent,
        Ok(_) => return Err("Invalid execution intent.".into()),
        Err(message) if missing_work(&message) => {
            return absent_execution_record(runtime, id).await;
        }
        Err(message) => return Err(message),
    };
    let mut events = Vec::new();
    let mut after = 0;
    let status = loop {
        let suffix = format!(
            "/execution-intents/{}/quantum-run?page_size=100&after_sequence={after}",
            intent.id
        );
        let page = match runtime
            .request::<ExecutionRunPage>(Method::GET, &work_path(id, &suffix)?, None)
            .await
        {
            Ok(page) => page,
            Err(message) if after == 0 && missing_work(&message) => {
                return absent_execution_record(runtime, id).await;
            }
            Err(message) => return Err(message),
        };
        if page.events.is_empty() {
            break Some(page.status);
        }
        if page.next_after <= after {
            return Err("Saved execution record did not advance.".into());
        }
        after = page.next_after;
        events.extend(page.events);
    };
    Ok(ExecutionRecordView { status, events })
}

#[tauri::command]
pub(crate) async fn work_intake_status(
    runtime: State<'_, WorkRuntime>,
) -> Result<IntakeStatusView, String> {
    runtime.intake_status().await
}

#[tauri::command]
pub(crate) async fn work_intake_turn(
    runtime: State<'_, WorkRuntime>,
    id: String,
    sequence: i64,
) -> Result<Option<IntakeTurnView>, String> {
    if sequence < 1 {
        return Err("Invalid turn sequence".into());
    }
    let page: Vec<IntakeTurnView> = runtime
        .request(
            Method::GET,
            &work_path(
                &id,
                &format!("/intake-turns?after_sequence={}", sequence - 1),
            )?,
            None,
        )
        .await?;
    Ok(page
        .into_iter()
        .next()
        .filter(|turn| turn.sequence == sequence))
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    const FIXTURE_TIME: &str = "2026-01-01T00:00:00+00:00";
    const FIXTURE_INTENT: &str = "00000000-0000-4000-8000-000000000061";
    const FIXTURE_CANDIDATE: &str = "00000000-0000-4000-8000-000000000062";
    const FIXTURE_TURN: &str = "00000000-0000-4000-8000-000000000063";

    fn synthetic_intent(database: &rusqlite::Connection, work: &str) {
        // Durable readback fixture only: no admission, invocation, or model.
        database.pragma_update(None, "foreign_keys", true).unwrap();
        database
            .execute(
                "INSERT INTO roe_candidates \
                 (id, work_id, version, turn_id, turn_sequence, document, document_sha256, \
                  policy_sha256, created_at) VALUES (?1, ?2, 1, ?3, 1, X'010203', ?4, ?4, ?5)",
                rusqlite::params![
                    FIXTURE_CANDIDATE,
                    work,
                    FIXTURE_TURN,
                    "11".repeat(32),
                    FIXTURE_TIME,
                ],
            )
            .unwrap();
        database
            .execute(
                "INSERT INTO execution_intents \
                 (id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
                  turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, \
                  sandbox_image, created_at) \
                 SELECT ?1, id, 'synthetic-intent', owner_nonce, ?2, 1, ?3, 1, ?4, ?5, ?5, ?6, ?7 \
                 FROM works WHERE id = ?8",
                rusqlite::params![
                    FIXTURE_INTENT,
                    FIXTURE_CANDIDATE,
                    FIXTURE_TURN,
                    "00000000-0000-4000-8000-000000000064",
                    "11".repeat(32),
                    format!("registry.example/synthetic@sha256:{}", "55".repeat(32)),
                    FIXTURE_TIME,
                    work,
                ],
            )
            .unwrap();
    }

    fn synthetic_ready_run(database: &rusqlite::Connection, work: &str) {
        database
            .execute(
                "INSERT INTO sandbox_reconciliations \
                 (work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at) \
                 VALUES (?1, ?2, 'reconciling', ?3, NULL, ?4, ?4)",
                rusqlite::params![
                    work,
                    FIXTURE_INTENT,
                    "00000000-0000-4000-8000-000000000065",
                    FIXTURE_TIME,
                ],
            )
            .unwrap();
        database
            .execute(
                "INSERT INTO sandbox_bindings \
                 (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
                  runtime_generation, effective_policy_version, effective_policy_sha256, \
                  image_evidence, binding_digest, admitted_at) \
                 VALUES (?1, ?2, 'synthetic-workspace', 'synthetic-workspace', ?3, \
                  'synthetic-sandbox', 'synthetic-generation', 1, ?4, 'synthetic-image', ?4, ?5)",
                rusqlite::params![
                    work,
                    FIXTURE_INTENT,
                    "00000000-0000-4000-8000-000000000066",
                    "44".repeat(32),
                    FIXTURE_TIME,
                ],
            )
            .unwrap();
        database
            .execute(
                "INSERT INTO quantum_runs \
                 (id, work_id, intent_id, binding_digest, runtime_generation, checkpoint_thread_id, \
                  graph_id, graph_revision_sha256, state, active_attempt_id, latest_attempt_ordinal, \
                  next_event_sequence, resume_checkpoint_namespace, resume_checkpoint_id, revision, \
                  created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, 'synthetic-generation', ?5, 'work_v1', ?4, \
                  'ready', NULL, 0, 1, NULL, NULL, 0, ?6, ?6)",
                rusqlite::params![
                    "00000000-0000-4000-8000-000000000067",
                    work,
                    FIXTURE_INTENT,
                    "44".repeat(32),
                    "00000000-0000-4000-8000-000000000068",
                    FIXTURE_TIME,
                ],
            )
            .unwrap();
    }

    #[tokio::test]
    async fn native_work_execution_readback_distinguishes_absence_and_errors() {
        assert!(
            std::env::var_os("DECEPTICON_QUANTUM_MODEL_BASE_URL").is_none(),
            "Run this synthetic fixture without a configured model route"
        );
        let binary = PathBuf::from(std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER").unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("synthetic-desktop-history");
        let runtime = WorkRuntime::new(binary, home.clone());
        let created: WorkView = runtime
            .request(
                Method::POST,
                "/v1/works",
                Some(serde_json::json!({
                    "request_id": "synthetic-desktop-history",
                    "first_message": "Synthetic saved first message; no provider"
                })),
            )
            .await
            .unwrap();
        assert!(matches!(
            runtime.connection.lock().await.as_ref(),
            Some(Connection::Owned(_))
        ));
        let readiness: IntakeStatusView = runtime
            .request(Method::GET, "/v1/intake-status", None)
            .await
            .unwrap();
        assert!(!readiness.configured);

        let absent = read_execution_record(&runtime, &created.id).await.unwrap();
        assert_eq!(absent.status, None);
        assert!(absent.events.is_empty());
        let missing = read_execution_record(&runtime, "work-00000000-0000-4000-8000-000000000069")
            .await
            .err()
            .expect("nonexistent Work must not become absent execution");
        assert!(missing_work(&missing));
        let _: WorkView = runtime
            .request(
                Method::POST,
                &work_path(&created.id, "/provision").unwrap(),
                None,
            )
            .await
            .unwrap();

        let database =
            rusqlite::Connection::open(home.join("state/engagements/index.sqlite")).unwrap();
        database.busy_timeout(Duration::from_secs(5)).unwrap();
        synthetic_intent(&database, &created.id);
        let no_run = read_execution_record(&runtime, &created.id).await.unwrap();
        assert_eq!(no_run.status, None);
        assert!(no_run.events.is_empty());

        synthetic_ready_run(&database, &created.id);
        let saved = read_execution_record(&runtime, &created.id).await.unwrap();
        assert_eq!(saved.status.as_deref(), Some("ready"));
        assert!(saved.events.is_empty());
        database
            .execute(
                "UPDATE quantum_runs SET updated_at = 'invalid-timestamp' WHERE work_id = ?1",
                [&created.id],
            )
            .unwrap();
        let failure = read_execution_record(&runtime, &created.id)
            .await
            .err()
            .expect("storage failure must not become absent execution");
        assert!(failure.contains("could not be saved"));
        let first: FirstMessageView = runtime
            .request(
                Method::GET,
                &work_path(&created.id, "/first-message").unwrap(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.content, "Synthetic saved first message; no provider");
        let history: Vec<IntakeTurnView> = runtime
            .request(
                Method::GET,
                &work_path(&created.id, "/intake-turns?after_sequence=0").unwrap(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(history[0].work_id, created.id);
        assert_eq!(history[0].user_content, first.content);
        drop(database);

        // Exercise actual HTTP authentication and transport failures as well.
        let mut connection = runtime.connection.lock().await;
        let original_token = match connection.as_mut().unwrap() {
            Connection::Owned(owned) => {
                std::mem::replace(&mut owned.token, "invalid-fixture-token".into())
            }
            Connection::Attached(_) => unreachable!(),
        };
        let unauthorized = runtime
            .request_with(
                connection.as_ref().unwrap(),
                Method::GET,
                &work_path(&created.id, "/execution-intents/current").unwrap(),
                None,
            )
            .await
            .err()
            .expect("invalid bootstrap token must be rejected");
        assert!(unauthorized.reset_connection);
        assert!(unauthorized.message.contains("lost its connection"));
        if let Some(Connection::Owned(owned)) = connection.as_mut() {
            owned.token = original_token;
            owned.child.start_kill().unwrap();
            owned.child.wait().await.unwrap();
        }
        let disconnected = runtime
            .request_with(
                connection.as_ref().unwrap(),
                Method::GET,
                &work_path(&created.id, "/execution-intents/current").unwrap(),
                None,
            )
            .await
            .err()
            .expect("stopped service must not become absent execution");
        assert!(disconnected.reset_connection);
        assert!(disconnected.message.contains("unavailable"));
    }

    #[tokio::test]
    async fn native_work_host_attaches_to_existing_service() {
        let binary = PathBuf::from(std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER").unwrap());
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("decepticon-home");
        let first = WorkRuntime::new(binary.clone(), home.clone());
        let created: WorkView = first
            .request(
                Method::POST,
                "/v1/works",
                Some(serde_json::json!({
                    "request_id": "desktop-attach-test",
                    "first_message": "Authorized desktop integration test"
                })),
            )
            .await
            .unwrap();
        assert!(matches!(
            first.connection.lock().await.as_ref(),
            Some(Connection::Owned(_))
        ));

        let second = WorkRuntime::new(binary, home);
        let listed: Vec<WorkView> = second
            .request(Method::GET, "/v1/works?offset=0&limit=100", None)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
        assert!(matches!(
            second.connection.lock().await.as_ref(),
            Some(Connection::Attached(_))
        ));

        let readiness: IntakeStatusView = second
            .request(Method::GET, "/v1/intake-status", None)
            .await
            .unwrap();
        assert!(!readiness.configured);
        let message: FirstMessageView = second
            .request(
                Method::GET,
                &work_path(&created.id, "/first-message").unwrap(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(message.content, "Authorized desktop integration test");

        if let Some(Connection::Owned(owned)) = first.connection.lock().await.as_mut() {
            owned.child.start_kill().unwrap();
            owned.child.wait().await.unwrap();
        }
    }
}
