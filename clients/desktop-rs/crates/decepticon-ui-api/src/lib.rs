use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use reqwest::{Client, Method, redirect::Policy};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::Mutex,
    time::timeout,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const ATTACH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_RESPONSE_BYTES: usize = 16 * 1_048_576;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError(String);

impl ApiError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ApiError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Attached,
    Spawned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionDetails {
    pub mode: ConnectionMode,
    pub port: Option<u16>,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Work {
    pub id: String,
    pub title: String,
    pub state: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FirstMessage {
    pub id: String,
    pub work_id: String,
    pub request_id: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IntakeTurn {
    pub sequence: i64,
    pub id: String,
    pub work_id: String,
    pub request_id: String,
    pub user_content: String,
    pub assistant_content: Option<String>,
    pub state: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IntakeStatus {
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionQuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionQuestion {
    pub id: String,
    pub question: String,
    pub header: String,
    pub options: Vec<ExecutionQuestionOption>,
    pub multi_select: bool,
    pub allow_other: bool,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ExecutionContentFields {
    pub content: Option<String>,
    pub tool_name: Option<String>,
    pub phase: Option<String>,
    pub truncated: Option<bool>,
    pub questions: Option<Vec<ExecutionQuestion>>,
    pub count: Option<u64>,
    pub spent_usd: Option<serde_json::Value>,
    pub cap_usd: Option<serde_json::Value>,
    pub used_pct: Option<serde_json::Value>,
    pub status: Option<String>,
    pub exhausted: Option<bool>,
    pub kind: Option<String>,
    pub code: Option<String>,
    pub detail: Option<String>,
    pub agent: Option<String>,
    pub tool_args: Option<serde_json::Value>,
    pub question: Option<String>,
    pub header: Option<String>,
    pub options: Option<Vec<ExecutionQuestionOption>>,
    pub multi_select: Option<bool>,
    pub allow_other: Option<bool>,
    #[serde(flatten)]
    pub additional: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Execution content is an evolving service payload. Known payload types get
/// named variants while new types retain their complete JSON fields.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecutionContent {
    AiMessage(ExecutionContentFields),
    Phase(ExecutionContentFields),
    ToolCall(ExecutionContentFields),
    ToolResult(ExecutionContentFields),
    BashResult(ExecutionContentFields),
    Budget(ExecutionContentFields),
    AskUserQuestion(ExecutionContentFields),
    Status(ExecutionContentFields),
    Unknown {
        content_type: String,
        fields: std::collections::BTreeMap<String, serde_json::Value>,
    },
}

impl ExecutionContent {
    pub fn content_type(&self) -> &str {
        match self {
            Self::AiMessage(_) => "ai_message",
            Self::Phase(_) => "phase",
            Self::ToolCall(_) => "tool_call",
            Self::ToolResult(_) => "tool_result",
            Self::BashResult(_) => "bash_result",
            Self::Budget(_) => "budget",
            Self::AskUserQuestion(_) => "ask_user_question",
            Self::Status(_) => "status",
            Self::Unknown { content_type, .. } => content_type,
        }
    }

    pub fn fields(&self) -> Option<&ExecutionContentFields> {
        match self {
            Self::AiMessage(fields)
            | Self::Phase(fields)
            | Self::ToolCall(fields)
            | Self::ToolResult(fields)
            | Self::BashResult(fields)
            | Self::Budget(fields)
            | Self::AskUserQuestion(fields)
            | Self::Status(fields) => Some(fields),
            Self::Unknown { .. } => None,
        }
    }
}

impl<'de> Deserialize<'de> for ExecutionContent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let mut object = value
            .as_object()
            .cloned()
            .ok_or_else(|| serde::de::Error::custom("execution content must be an object"))?;
        let content_type = object
            .remove("type")
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        let payload = serde_json::Value::Object(object);
        let known = match content_type.as_str() {
            "ai_message" => Some(0),
            "phase" => Some(1),
            "tool_call" => Some(2),
            "tool_result" => Some(3),
            "bash_result" => Some(4),
            "budget" => Some(5),
            "ask_user_question" => Some(6),
            "status" => Some(7),
            _ => None,
        };
        if let Some(kind) = known {
            let fields = serde_json::from_value(payload).map_err(serde::de::Error::custom)?;
            Ok(match kind {
                0 => Self::AiMessage(fields),
                1 => Self::Phase(fields),
                2 => Self::ToolCall(fields),
                3 => Self::ToolResult(fields),
                4 => Self::BashResult(fields),
                5 => Self::Budget(fields),
                6 => Self::AskUserQuestion(fields),
                _ => Self::Status(fields),
            })
        } else {
            let fields = payload
                .as_object()
                .expect("object payload")
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            Ok(Self::Unknown {
                content_type,
                fields,
            })
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ExecutionEvent {
    pub sequence: u64,
    pub kind: String,
    pub created_at: String,
    pub content: ExecutionContent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionIntent {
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

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ExecutionRunPage {
    pub status: String,
    pub events: Vec<ExecutionEvent>,
    pub next_after: u64,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ExecutionRecord {
    pub status: Option<String>,
    pub events: Vec<ExecutionEvent>,
}

#[derive(Clone)]
pub struct WorkApi {
    inner: Arc<Inner>,
}

struct Inner {
    binary: PathBuf,
    home: PathBuf,
    client: Client,
    connection: Mutex<Option<Connection>>,
}

enum Connection {
    Owned(OwnedChild),
    Attached {
        client: Client,
        base_url: String,
        endpoint: String,
    },
}

struct AttachedClient {
    client: Client,
    endpoint: String,
}

struct OwnedChild {
    child: Child,
    port: u16,
    // This is intentionally private and is never exposed through logs, errors,
    // serialization, or a public accessor.
    token: String,
}

struct StartupGuard(Option<OwnedChild>);

impl StartupGuard {
    fn owned(&self) -> &OwnedChild {
        self.0.as_ref().expect("startup child")
    }

    fn owned_mut(&mut self) -> &mut OwnedChild {
        self.0.as_mut().expect("startup child")
    }

    async fn stop(&mut self) {
        if let Some(owned) = self.0.as_mut() {
            let _ = owned.child.start_kill();
            if owned.child.wait().await.is_ok() {
                self.0 = None;
            }
        }
    }

    fn finish(mut self) -> OwnedChild {
        self.0.take().expect("startup child")
    }
}

impl Drop for StartupGuard {
    fn drop(&mut self) {
        if let Some(owned) = self.0.as_mut() {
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

impl WorkApi {
    pub fn new(binary: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Result<Self, ApiError> {
        let home = home.into();
        if !home.is_absolute() {
            return Err(ApiError::new("DECEPTICON_HOME must be an absolute path"));
        }
        let client =
            local_http_client().map_err(|_| ApiError::new("Cannot create local HTTP client"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                binary: binary.into(),
                home,
                client,
                connection: Mutex::new(None),
            }),
        })
    }

    pub async fn connection_mode(&self) -> Option<ConnectionMode> {
        let guard = self.inner.connection.lock().await;
        guard.as_ref().map(|connection| match connection {
            Connection::Owned(_) => ConnectionMode::Spawned,
            Connection::Attached { .. } => ConnectionMode::Attached,
        })
    }

    /// Public connection metadata contains no bootstrap credentials.
    pub async fn connection_details(&self) -> Option<ConnectionDetails> {
        let guard = self.inner.connection.lock().await;
        guard.as_ref().map(|connection| match connection {
            Connection::Owned(owned) => ConnectionDetails {
                mode: ConnectionMode::Spawned,
                port: Some(owned.port),
                endpoint: None,
            },
            Connection::Attached { endpoint, .. } => ConnectionDetails {
                mode: ConnectionMode::Attached,
                port: None,
                endpoint: Some(endpoint.clone()),
            },
        })
    }

    /// Stop only the service child this API instance spawned. Attached services
    /// remain owned by their original CLI, TUI, or desktop process.
    pub async fn shutdown_spawned_service(&self) -> Result<(), ApiError> {
        let mut guard = self.inner.connection.lock().await;
        if let Some(Connection::Owned(owned)) = guard.as_mut() {
            let _ = owned.child.start_kill();
            owned
                .child
                .wait()
                .await
                .map_err(|_| ApiError::new("Cannot stop local work service"))?;
            *guard = None;
        }
        Ok(())
    }

    pub async fn list_works(&self, offset: u32, limit: u32) -> Result<Vec<Work>, ApiError> {
        self.request(
            Method::GET,
            &format!("/v1/works?offset={offset}&limit={limit}"),
            None,
        )
        .await
    }

    pub async fn list_all_works(&self) -> Result<Vec<Work>, ApiError> {
        let mut works = Vec::new();
        loop {
            let page = self.list_works(works.len() as u32, 100).await?;
            let page_len = page.len();
            works.extend(page);
            if page_len < 100 {
                return Ok(works);
            }
        }
    }

    pub async fn get_work(&self, id: &str) -> Result<Work, ApiError> {
        self.request(Method::GET, &work_path(id, "")?, None).await
    }

    pub async fn first_message(&self, id: &str) -> Result<FirstMessage, ApiError> {
        self.request(Method::GET, &work_path(id, "/first-message")?, None)
            .await
    }

    pub async fn create_work(
        &self,
        request_id: &str,
        first_message: &str,
    ) -> Result<Work, ApiError> {
        self.request(
            Method::POST,
            "/v1/works",
            Some(serde_json::json!({
                "request_id": request_id,
                "first_message": first_message,
            })),
        )
        .await
    }

    pub async fn provision_work(&self, id: &str) -> Result<Work, ApiError> {
        self.request(Method::POST, &work_path(id, "/provision")?, None)
            .await
    }

    pub async fn send_intake_turn(
        &self,
        id: &str,
        request_id: &str,
        content: &str,
    ) -> Result<IntakeTurn, ApiError> {
        self.request(
            Method::POST,
            &work_path(id, "/intake-turns")?,
            Some(serde_json::json!({
                "request_id": request_id,
                "content": content,
            })),
        )
        .await
    }

    pub async fn intake_turns_after(
        &self,
        id: &str,
        after_sequence: i64,
    ) -> Result<Vec<IntakeTurn>, ApiError> {
        self.request(
            Method::GET,
            &work_path(
                id,
                &format!("/intake-turns?after_sequence={after_sequence}"),
            )?,
            None,
        )
        .await
    }

    pub async fn intake_status(&self) -> Result<IntakeStatus, ApiError> {
        self.request(Method::GET, "/v1/intake-status", None).await
    }

    pub async fn current_execution_intent(&self, id: &str) -> Result<ExecutionIntent, ApiError> {
        self.request(
            Method::GET,
            &work_path(id, "/execution-intents/current")?,
            None,
        )
        .await
    }

    /// Resolve the service's 404-as-no-current-intent response without
    /// confusing it with a deleted Work. A missing Work still returns an error.
    pub async fn current_execution_intent_if_present(
        &self,
        id: &str,
    ) -> Result<Option<ExecutionIntent>, ApiError> {
        match self.current_execution_intent(id).await {
            Ok(intent) => Ok(Some(intent)),
            Err(error)
                if error.to_string() == "This work could not be found. Refresh the work list." =>
            {
                self.get_work(id).await?;
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn quantum_run_page(
        &self,
        id: &str,
        intent_id: &str,
        page_size: u32,
        after_sequence: u64,
    ) -> Result<ExecutionRunPage, ApiError> {
        let suffix = format!(
            "/execution-intents/{}/quantum-run?page_size={page_size}&after_sequence={after_sequence}",
            valid_runtime_id(intent_id)
                .then_some(intent_id)
                .ok_or_else(|| ApiError::new("Invalid execution intent identifier"))?
        );
        self.request(Method::GET, &work_path(id, &suffix)?, None)
            .await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, ApiError> {
        let mut guard = self.inner.connection.lock().await;
        let stopped = match guard.as_mut() {
            Some(Connection::Owned(owned)) => owned
                .child
                .try_wait()
                .map_err(|_| ApiError::new("Cannot inspect local work service"))?
                .is_some(),
            Some(Connection::Attached { .. }) => false,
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
                return Err(ApiError::new(error.message));
            }
        };
        match serde_json::from_value(value) {
            Ok(parsed) => Ok(parsed),
            Err(_) => {
                *guard = None;
                Err(ApiError::new("Invalid local work reply"))
            }
        }
    }

    async fn connect_or_start(&self) -> Result<Connection, ApiError> {
        std::fs::create_dir_all(&self.inner.home)
            .map_err(|_| ApiError::new("Cannot create private work directory"))?;
        let attached = self.attach_client().await;
        if let Some(attached) = attached.as_ref()
            && self
                .probe(&Connection::Attached {
                    client: attached.client.clone(),
                    base_url: "http://localhost".into(),
                    endpoint: attached.endpoint.clone(),
                })
                .await
        {
            return Ok(Connection::Attached {
                client: attached.client.clone(),
                base_url: "http://localhost".into(),
                endpoint: attached.endpoint.clone(),
            });
        }

        match self.start_owned(attached.as_ref()).await {
            Ok(owned) => Ok(Connection::Owned(owned)),
            Err(error) => {
                if let Some(attached) = attached {
                    let connection = Connection::Attached {
                        client: attached.client,
                        base_url: "http://localhost".into(),
                        endpoint: attached.endpoint,
                    };
                    for _ in 0..20 {
                        if self.probe(&connection).await {
                            return Ok(connection);
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
                Err(error)
            }
        }
    }

    #[cfg(any(unix, windows))]
    async fn attach_client(&self) -> Option<AttachedClient> {
        let mut child = Command::new(&self.inner.binary)
            .arg("--attach-endpoint")
            .arg("--home")
            .arg(&self.inner.home)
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
        let mut builder = local_http_builder();
        #[cfg(unix)]
        {
            builder = builder.unix_socket(endpoint.endpoint.as_str());
        }
        #[cfg(windows)]
        {
            builder = builder.windows_named_pipe(endpoint.endpoint.as_str());
        }
        Some(AttachedClient {
            client: builder.build().ok()?,
            endpoint: endpoint.endpoint,
        })
    }

    #[cfg(not(any(unix, windows)))]
    async fn attach_client(&self) -> Option<AttachedClient> {
        None
    }

    async fn probe(&self, connection: &Connection) -> bool {
        timeout(
            ATTACH_PROBE_TIMEOUT,
            self.request_with::<Vec<Work>>(
                connection,
                Method::GET,
                "/v1/works?offset=0&limit=1",
                None,
            ),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .is_some()
    }

    async fn start_owned(&self, attached: Option<&AttachedClient>) -> Result<OwnedChild, ApiError> {
        #[cfg(any(unix, windows))]
        if attached.is_none() {
            return Err(ApiError::new("Protected local Work endpoint unavailable"));
        }
        #[cfg(not(any(unix, windows)))]
        let _ = attached;

        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret)
            .map_err(|_| ApiError::new("Cannot create local work secret"))?;
        let child = Command::new(&self.inner.binary)
            .arg("--home")
            .arg(&self.inner.home)
            .arg("--port")
            .arg("0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(cfg!(any(test, not(any(unix, windows)))))
            .spawn()
            .map_err(|_| ApiError::new("Cannot start local work service"))?;
        let mut startup_guard = StartupGuard(Some(OwnedChild {
            child,
            port: 0,
            token: data_encoding::HEXLOWER.encode(&secret),
        }));
        let startup = async {
            let child = &mut startup_guard.owned_mut().child;
            let mut input = child.stdin.take().ok_or("Missing work service input")?;
            input
                .write_all(&secret)
                .await
                .map_err(|_| "Cannot send work service secret")?;
            drop(input);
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
            Ok::<Startup, &str>(startup)
        }
        .await;
        let startup = match startup {
            Ok(startup) => startup,
            Err(error) => {
                startup_guard.stop().await;
                return Err(ApiError::new(error));
            }
        };
        startup_guard.owned_mut().port = startup.port;

        let mut retries = 0;
        loop {
            match self
                .request_owned_credentials::<Vec<Work>>(
                    startup_guard.owned().port,
                    &startup_guard.owned().token,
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
                    return Err(ApiError::new(error.message));
                }
            }
        }
        #[cfg(any(unix, windows))]
        {
            let client = attached.expect("protected endpoint checked");
            let connection = Connection::Attached {
                client: client.client.clone(),
                base_url: "http://localhost".into(),
                endpoint: client.endpoint.clone(),
            };
            let mut ready = false;
            for _ in 0..20 {
                if self.probe(&connection).await {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if !ready {
                startup_guard.stop().await;
                return Err(ApiError::new("Protected local Work endpoint unavailable"));
            }
        }
        Ok(startup_guard.finish())
    }

    async fn request_with<T: DeserializeOwned>(
        &self,
        connection: &Connection,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, RequestFailure> {
        let mut request = match connection {
            Connection::Owned(owned) => {
                return self
                    .request_owned_credentials(owned.port, &owned.token, method, path, body)
                    .await;
            }
            Connection::Attached {
                client, base_url, ..
            } => client.request(method, format!("{base_url}{path}")),
        };
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| RequestFailure::disconnected("Local work service unavailable"))?;
        read_json_response(&mut response).await
    }

    async fn request_owned_credentials<T: DeserializeOwned>(
        &self,
        port: u16,
        token: &str,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, RequestFailure> {
        let mut request = self
            .inner
            .client
            .request(method, format!("http://127.0.0.1:{port}{path}"))
            .header("x-decepticon-work-auth", token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| RequestFailure::disconnected("Local work service unavailable"))?;
        read_json_response(&mut response).await
    }
}

async fn read_json_response<T: DeserializeOwned>(
    response: &mut reqwest::Response,
) -> Result<T, RequestFailure> {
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

fn local_http_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .timeout(REQUEST_TIMEOUT)
}

fn local_http_client() -> Result<Client, reqwest::Error> {
    local_http_builder().build()
}

fn valid_runtime_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn work_path(id: &str, suffix: &str) -> Result<String, ApiError> {
    if !valid_runtime_id(id) {
        return Err(ApiError::new("Invalid work identifier"));
    }
    Ok(format!("/v1/works/{id}{suffix}"))
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, net::SocketAddr};

    use axum::{
        Json, Router,
        extract::Query,
        http::StatusCode,
        response::{IntoResponse, Redirect},
        routing::get,
    };

    use super::*;

    async fn list_handler(Query(query): Query<HashMap<String, String>>) -> Json<Vec<Work>> {
        assert_eq!(query.get("offset").map(String::as_str), Some("9"));
        assert_eq!(query.get("limit").map(String::as_str), Some("7"));
        Json(vec![Work {
            id: "work-one".into(),
            title: "Local verification".into(),
            state: "interviewing".into(),
            created_at: "2026-12-30T09:00:00Z".into(),
        }])
    }

    async fn create_handler(Json(body): Json<serde_json::Value>) -> Result<Json<Work>, StatusCode> {
        if body["request_id"].as_str() != Some("request-new")
            || body["first_message"].as_str() != Some("Please assess this local lab.")
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Json(Work {
            id: "work-created".into(),
            title: "Please assess this local lab.".into(),
            state: "provisioning".into(),
            created_at: "2026-12-30T09:01:00Z".into(),
        }))
    }

    async fn provision_handler() -> Json<Work> {
        Json(Work {
            id: "work-created".into(),
            title: "Please assess this local lab.".into(),
            state: "interviewing".into(),
            created_at: "2026-12-30T09:01:00Z".into(),
        })
    }

    async fn send_turn_handler(
        Json(body): Json<serde_json::Value>,
    ) -> Result<Json<IntakeTurn>, StatusCode> {
        if body["request_id"].as_str() != Some("request-turn")
            || body["content"].as_str() != Some("Keep this within the lab subnet.")
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Json(IntakeTurn {
            sequence: 1,
            id: "turn-one".into(),
            work_id: "work-created".into(),
            request_id: "request-turn".into(),
            user_content: "Keep this within the lab subnet.".into(),
            assistant_content: None,
            state: "pending".into(),
            created_at: "2026-12-30T09:02:00Z".into(),
        }))
    }

    async fn intake_turns_handler(
        Query(query): Query<HashMap<String, String>>,
    ) -> Result<Json<Vec<IntakeTurn>>, StatusCode> {
        let after = query
            .get("after_sequence")
            .ok_or(StatusCode::BAD_REQUEST)?
            .parse::<i64>()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        Ok(Json(if after < 1 {
            vec![IntakeTurn {
                sequence: 1,
                id: "turn-one".into(),
                work_id: "work-created".into(),
                request_id: "request-turn".into(),
                user_content: "Keep this within the lab subnet.".into(),
                assistant_content: None,
                state: "pending".into(),
                created_at: "2026-12-30T09:02:00Z".into(),
            }]
        } else {
            Vec::new()
        }))
    }

    fn intent() -> ExecutionIntent {
        ExecutionIntent {
            id: "intent-one".into(),
            work_id: "work-created".into(),
            client_request_id: "request-new".into(),
            candidate_id: "candidate-one".into(),
            candidate_version: 1,
            turn_id: "turn-one".into(),
            turn_sequence: 1,
            operator_action_id: "action-one".into(),
            roe_sha256: "a".repeat(64),
            policy_sha256: "b".repeat(64),
            sandbox_image: "local-test-image".into(),
            created_at: "2026-12-30T09:03:00Z".into(),
        }
    }

    async fn current_intent_handler() -> Json<ExecutionIntent> {
        Json(intent())
    }

    async fn quantum_run_handler(
        Query(query): Query<HashMap<String, String>>,
    ) -> Result<Json<serde_json::Value>, StatusCode> {
        if query.get("page_size").map(String::as_str) != Some("1") {
            return Err(StatusCode::BAD_REQUEST);
        }
        let after = query
            .get("after_sequence")
            .ok_or(StatusCode::BAD_REQUEST)?
            .parse::<u64>()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let (events, next_after) = match after {
            0 => (
                vec![serde_json::json!({
                    "sequence": 1,
                    "kind": "observation",
                    "created_at": "2026-12-30T09:03:01Z",
                    "content": {
                        "type": "budget",
                        "spent_usd": 0.25,
                        "cap_usd": 1.0,
                        "used_pct": 25.0
                    }
                })],
                1,
            ),
            1 => (
                vec![serde_json::json!({
                    "sequence": 2,
                    "kind": "observation",
                    "created_at": "2026-12-30T09:03:02Z",
                    "content": {
                        "type": "new_runtime_event",
                        "detail": "kept for a newer client"
                    }
                })],
                2,
            ),
            _ => (Vec::new(), after),
        };
        Ok(Json(serde_json::json!({
            "status": "running",
            "events": events,
            "next_after": next_after,
        })))
    }

    async fn attention_handler() -> impl IntoResponse {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "code": "needs_attention" })),
        )
    }

    async fn redirect_handler() -> Redirect {
        Redirect::temporary("/redirected")
    }

    async fn redirected_list_handler() -> Json<Vec<Work>> {
        Json(Vec::new())
    }

    async fn api_for(server: SocketAddr) -> WorkApi {
        let api = WorkApi::new(
            "unused-work-server",
            std::env::temp_dir().join("decepticon-ui-api-test"),
        )
        .expect("valid test api");
        *api.inner.connection.lock().await = Some(Connection::Attached {
            client: local_http_client().expect("test HTTP client"),
            base_url: format!("http://{server}"),
            endpoint: format!("mock-endpoint-{server}"),
        });
        api
    }

    async fn serve(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock listener");
        let address = listener.local_addr().expect("mock address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("mock server");
        });
        (address, task)
    }

    #[tokio::test]
    async fn list_works_uses_query_and_deserializes_typed_response() {
        let (address, task) = serve(Router::new().route("/v1/works", get(list_handler))).await;
        let api = api_for(address).await;

        let connection = api.connection_details().await.expect("connection info");
        assert_eq!(connection.mode, ConnectionMode::Attached);
        assert_eq!(connection.port, None);
        assert_eq!(
            connection.endpoint.as_deref(),
            Some(format!("mock-endpoint-{address}").as_str())
        );

        let works = api.list_works(9, 7).await.expect("work list");

        assert_eq!(works.len(), 1);
        assert_eq!(works[0].id, "work-one");
        assert_eq!(works[0].state, "interviewing");
        task.abort();
    }

    #[tokio::test]
    async fn connection_details_expose_only_local_endpoint_metadata() {
        let (address, task) = serve(Router::new()).await;
        let api = api_for(address).await;

        let details = api.connection_details().await.expect("connection details");
        assert_eq!(details.mode, ConnectionMode::Attached);
        assert_eq!(details.port, None);
        assert_eq!(
            details.endpoint.as_deref(),
            Some(format!("mock-endpoint-{address}").as_str())
        );
        assert!(
            !details
                .endpoint
                .as_deref()
                .unwrap_or_default()
                .contains("bootstrap")
        );

        task.abort();
    }

    #[tokio::test]
    async fn service_errors_are_mapped_to_operator_guidance() {
        let (address, task) =
            serve(Router::new().route("/v1/works/{id}", get(attention_handler))).await;
        let api = api_for(address).await;

        let error = api.get_work("work-one").await.expect_err("service error");

        assert_eq!(
            error.to_string(),
            "This work needs attention. Review its local state before sending another message."
        );
        task.abort();
    }

    #[tokio::test]
    async fn invalid_ids_are_rejected_before_http() {
        let api = WorkApi::new("unused-work-server", std::env::temp_dir()).expect("valid test api");
        let error = api.get_work("../escape").await.expect_err("invalid id");
        assert_eq!(error.to_string(), "Invalid work identifier");
    }

    #[tokio::test]
    async fn create_provision_send_and_poll_use_the_documented_routes() {
        let app = Router::new()
            .route("/v1/works", axum::routing::post(create_handler))
            .route(
                "/v1/works/{id}/provision",
                axum::routing::post(provision_handler),
            )
            .route(
                "/v1/works/{id}/intake-turns",
                axum::routing::post(send_turn_handler),
            )
            .route("/v1/works/{id}/intake-turns", get(intake_turns_handler));
        let (address, task) = serve(app).await;
        let api = api_for(address).await;

        let created = api
            .create_work("request-new", "Please assess this local lab.")
            .await
            .expect("create work");
        assert_eq!(created.id, "work-created");
        assert_eq!(created.state, "provisioning");

        let provisioned = api
            .provision_work(&created.id)
            .await
            .expect("provision work");
        assert_eq!(provisioned.state, "interviewing");

        let sent = api
            .send_intake_turn(
                &created.id,
                "request-turn",
                "Keep this within the lab subnet.",
            )
            .await
            .expect("send intake turn");
        assert_eq!(sent.sequence, 1);
        assert_eq!(sent.assistant_content, None);

        let turns = api
            .intake_turns_after(&created.id, 0)
            .await
            .expect("fetch intake turns");
        assert_eq!(turns, vec![sent]);
        assert!(
            api.intake_turns_after(&created.id, 1)
                .await
                .expect("fetch next page")
                .is_empty()
        );
        task.abort();
    }

    #[tokio::test]
    async fn execution_intent_and_paginated_run_keep_unknown_content() {
        let app = Router::new()
            .route(
                "/v1/works/{id}/execution-intents/current",
                get(current_intent_handler),
            )
            .route(
                "/v1/works/{work}/execution-intents/{intent}/quantum-run",
                get(quantum_run_handler),
            );
        let (address, task) = serve(app).await;
        let api = api_for(address).await;

        let current = api
            .current_execution_intent("work-created")
            .await
            .expect("current intent");
        assert_eq!(current.id, "intent-one");

        let first = api
            .quantum_run_page("work-created", &current.id, 1, 0)
            .await
            .expect("first run page");
        assert_eq!(first.status, "running");
        assert_eq!(first.next_after, 1);
        assert_eq!(first.events[0].content.content_type(), "budget");
        assert_eq!(
            first.events[0]
                .content
                .fields()
                .and_then(|fields| fields.used_pct.as_ref())
                .and_then(serde_json::Value::as_f64),
            Some(25.0)
        );

        let second = api
            .quantum_run_page("work-created", &current.id, 1, first.next_after)
            .await
            .expect("second run page");
        assert_eq!(second.next_after, 2);
        match &second.events[0].content {
            ExecutionContent::Unknown {
                content_type,
                fields,
            } => {
                assert_eq!(content_type, "new_runtime_event");
                assert_eq!(fields["detail"], "kept for a newer client");
            }
            content => panic!("expected unknown content passthrough, got {content:?}"),
        }
        task.abort();
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let app = Router::new()
            .route("/v1/works", get(redirect_handler))
            .route("/redirected", get(redirected_list_handler));
        let (address, task) = serve(app).await;
        let api = api_for(address).await;

        let error = api.list_works(0, 100).await.expect_err("redirect refused");

        assert_eq!(
            error.to_string(),
            "The local work service could not complete this request. Try again."
        );
        task.abort();
    }

    #[tokio::test]
    async fn real_work_server_spawn_and_list_smoke_when_binary_is_configured() {
        let Some(binary) = std::env::var_os("DECEPTICON_DESKTOP_WORK_SERVER") else {
            return;
        };
        let home = tempfile::tempdir().expect("isolated Decepticon home");
        let binary = PathBuf::from(binary);
        let api = WorkApi::new(binary.clone(), home.path()).expect("real service api");

        let works = api.list_all_works().await.expect("real work list");
        assert!(works.is_empty());
        assert_eq!(api.connection_mode().await, Some(ConnectionMode::Spawned));
        let spawned_details = api.connection_details().await.expect("spawned details");
        assert_eq!(spawned_details.mode, ConnectionMode::Spawned);
        assert!(spawned_details.port.is_some_and(|port| port > 0));
        assert!(spawned_details.endpoint.is_none());

        let attached = WorkApi::new(binary, home.path()).expect("attaching service api");
        assert!(
            attached
                .list_all_works()
                .await
                .expect("attached work list")
                .is_empty()
        );
        assert_eq!(
            attached.connection_mode().await,
            Some(ConnectionMode::Attached)
        );
        let attached_details = attached
            .connection_details()
            .await
            .expect("attached details");
        assert_eq!(attached_details.mode, ConnectionMode::Attached);
        assert!(attached_details.port.is_none());
        assert!(attached_details.endpoint.is_some());

        let intake_status = api.intake_status().await.expect("real intake status");

        let request_id = uuid::Uuid::new_v4().to_string();
        let work = api
            .create_work(&request_id, "Assess the isolated local test lab.")
            .await
            .expect("create smoke engagement");
        assert_eq!(work.state, "provisioning");

        let provisioned = match api.provision_work(&work.id).await {
            Ok(provisioned) => provisioned,
            Err(error) if !intake_status.configured => {
                assert!(error.to_string().contains("needs attention"));
                assert!(
                    api.current_execution_intent_if_present(&work.id)
                        .await
                        .expect("read absent current execution intent")
                        .is_none(),
                    "unconfigured work must render as no run yet"
                );
                eprintln!(
                    "Real smoke: intake is unconfigured, provisioning is blocked, and current execution intent is absent."
                );
                api.shutdown_spawned_service()
                    .await
                    .expect("stop smoke service");
                return;
            }
            Err(error) => panic!("provision smoke engagement: {error}"),
        };
        assert_eq!(provisioned.state, "interviewing");

        let turn_request_id = uuid::Uuid::new_v4().to_string();
        let sent = api
            .send_intake_turn(
                &work.id,
                &turn_request_id,
                "Keep this smoke check within the local test lab.",
            )
            .await
            .expect("send smoke intake turn");
        let fetched = api
            .intake_turns_after(&work.id, 0)
            .await
            .expect("fetch smoke intake timeline");
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].sequence, sent.sequence);
        assert_eq!(fetched[0].id, sent.id);
        assert_eq!(fetched[0].request_id, turn_request_id);
        assert_eq!(
            fetched[0].user_content,
            "Keep this smoke check within the local test lab."
        );

        api.shutdown_spawned_service()
            .await
            .expect("stop smoke service");
    }
}
