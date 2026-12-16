//! Sandbox daemon operations carried over an admitted OpenShell session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::{Engine, engine::general_purpose::STANDARD};
use quantum_agent_harness::backends::{DownloadResponse, ExecuteResponse, Fut, UploadResponse};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::transport::OpenShellTransport;

/// The production implementation is `OpenShellTransport`, whose every call
/// verifies the host admission receipt. Tests use an in-memory route peer.
pub(crate) trait SessionRequest: Send + Sync {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        timeout: f64,
    ) -> Fut<'a, Result<Value, String>>;
}

impl SessionRequest for OpenShellTransport {
    fn request<'a>(
        &'a self,
        path: &'a str,
        body: Value,
        timeout: f64,
    ) -> Fut<'a, Result<Value, String>> {
        Box::pin(async move { OpenShellTransport::request(self, path, body, timeout).await })
    }
}

fn string<'a>(data: &'a Value, key: &str) -> Result<&'a str, String> {
    data.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Invalid sandbox response: missing {key}"))
}

fn files(data: &Value) -> Result<&[Value], String> {
    data.get("files")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| "Invalid sandbox file response".into())
}

pub fn normalize_workspace(workspace_path: Option<&str>) -> String {
    let path = workspace_path.unwrap_or("/workspace").trim();
    if path == "/workspace" {
        return path.into();
    }
    let Some(rest) = path.strip_prefix("/workspace/") else {
        return "/workspace".into();
    };
    let rest = rest.trim_end_matches('/');
    if rest.split('/').any(|part| {
        part.is_empty()
            || part.len() > 128
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    }) {
        return "/workspace".into();
    }
    format!("/workspace/{rest}")
}

pub fn mirror_key(session: &str, workspace_path: Option<&str>) -> String {
    let workspace = normalize_workspace(workspace_path);
    if workspace == "/workspace" {
        return session.into();
    }
    let digest = Sha1::digest(workspace.as_bytes());
    let slug = workspace.rsplit('/').next().unwrap_or("workspace");
    let safe_slug = slug
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || "_.-".contains(ch) {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let slug = if safe_slug.is_empty() {
        "workspace"
    } else {
        &safe_slug
    };
    format!(
        "{slug}-{:02x}{:02x}{:02x}{:02x}:{session}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackgroundJob {
    pub session: String,
    pub key: String,
    pub command: String,
    pub initial_markers: i64,
    pub started_at: f64,
    pub workspace_path: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub completed_at: Option<f64>,
    pub consumed: bool,
}

impl BackgroundJob {
    fn from_daemon(value: &Value) -> Result<Self, String> {
        Ok(Self {
            session: string(value, "session")?.into(),
            key: string(value, "key")?.into(),
            command: string(value, "command")?.into(),
            initial_markers: value
                .get("initial_markers")
                .and_then(Value::as_i64)
                .ok_or("Invalid background job: initial_markers")?,
            started_at: value
                .get("started_at")
                .and_then(Value::as_f64)
                .ok_or("Invalid background job: started_at")?,
            workspace_path: value
                .get("workspace_path")
                .and_then(Value::as_str)
                .unwrap_or("/workspace")
                .into(),
            status: value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("running")
                .into(),
            exit_code: value.get("exit_code").and_then(Value::as_i64),
            completed_at: value.get("completed_at").and_then(Value::as_f64),
            consumed: value
                .get("consumed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    fn provisional(session: &str, command: &str, workspace_path: Option<&str>) -> Self {
        let workspace = normalize_workspace(workspace_path);
        Self {
            session: session.into(),
            key: mirror_key(session, Some(&workspace)),
            command: command.into(),
            initial_markers: 0,
            started_at: 0.0,
            workspace_path: workspace,
            status: "running".into(),
            exit_code: None,
            completed_at: None,
            consumed: false,
        }
    }
}

pub struct SandboxDaemonClient {
    transport: Arc<dyn SessionRequest>,
    timeout: f64,
    jobs: Mutex<HashMap<String, BackgroundJob>>,
    observed: Mutex<HashMap<String, Instant>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImmutablePublishStatus {
    Created,
    AlreadyIdentical,
    Conflict,
    InvalidPath,
    Unsupported,
    IoError,
}

impl ImmutablePublishStatus {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "created" => Ok(Self::Created),
            "already_identical" => Ok(Self::AlreadyIdentical),
            "conflict" => Ok(Self::Conflict),
            "invalid_path" => Ok(Self::InvalidPath),
            "unsupported" => Ok(Self::Unsupported),
            "io_error" => Ok(Self::IoError),
            _ => Err("Invalid immutable publication response".into()),
        }
    }
}

impl SandboxDaemonClient {
    pub fn new(transport: Arc<OpenShellTransport>) -> Self {
        Self::with_request_transport(transport)
    }

    pub(crate) fn with_request_transport(transport: Arc<dyn SessionRequest>) -> Self {
        Self {
            transport,
            timeout: 120.0,
            jobs: Mutex::new(HashMap::new()),
            observed: Mutex::new(HashMap::new()),
        }
    }

    pub fn local_job(&self, session: &str, workspace_path: Option<&str>) -> Option<BackgroundJob> {
        self.jobs
            .lock()
            .ok()?
            .get(&mirror_key(session, workspace_path))
            .cloned()
    }

    pub fn local_jobs(&self, workspace_path: Option<&str>) -> Result<Vec<BackgroundJob>, String> {
        let workspace = normalize_workspace(workspace_path);
        let mut jobs: Vec<_> = self
            .jobs
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?
            .values()
            .filter(|job| job.workspace_path == workspace)
            .cloned()
            .collect();
        jobs.sort_by(|a, b| a.session.cmp(&b.session));
        Ok(jobs)
    }

    pub fn mark_consumed(&self, session: &str, workspace_path: Option<&str>) -> Result<(), String> {
        if let Some(job) = self
            .jobs
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?
            .get_mut(&mirror_key(session, workspace_path))
        {
            job.consumed = true;
        }
        Ok(())
    }

    pub fn job_elapsed(&self, job: &BackgroundJob) -> Result<f64, String> {
        if let Some(completed_at) = job.completed_at {
            return Ok((completed_at - job.started_at).max(0.0));
        }
        let observed = self
            .observed
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?;
        Ok(observed
            .get(&mirror_key(&job.session, Some(&job.workspace_path)))
            .map_or(0.0, |start| start.elapsed().as_secs_f64()))
    }

    fn register(&self, job: BackgroundJob, new_job: bool) -> Result<(), String> {
        let key = mirror_key(&job.session, Some(&job.workspace_path));
        let mut jobs = self
            .jobs
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?;
        if new_job {
            jobs.insert(key.clone(), job);
        } else {
            jobs.entry(key.clone())
                .and_modify(|old| {
                    let consumed = old.consumed
                        && old.started_at == job.started_at
                        && old.command == job.command;
                    *old = job.clone();
                    old.consumed |= consumed;
                })
                .or_insert(job);
        }
        drop(jobs);
        let mut observed = self
            .observed
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?;
        if new_job {
            observed.insert(key, Instant::now());
        } else {
            observed.entry(key).or_insert_with(Instant::now);
        }
        Ok(())
    }

    pub async fn execute(
        &self,
        command: &str,
        timeout: Option<i64>,
    ) -> Result<ExecuteResponse, String> {
        self.execute_request(command, timeout, None).await
    }

    pub async fn execute_with_stdin(
        &self,
        command: &str,
        timeout: Option<i64>,
        stdin: &[u8],
    ) -> Result<ExecuteResponse, String> {
        self.execute_request(command, timeout, Some(stdin)).await
    }

    async fn execute_request(
        &self,
        command: &str,
        timeout: Option<i64>,
        stdin: Option<&[u8]>,
    ) -> Result<ExecuteResponse, String> {
        let request_timeout = timeout.map_or(self.timeout, |seconds| seconds as f64 + 10.0);
        let mut body = json!({"command": command, "timeout": timeout});
        if let Some(stdin) = stdin {
            body["stdin_b64"] = json!(STANDARD.encode(stdin));
        }
        let data = self
            .transport
            .request("/execute", body, request_timeout)
            .await?;
        Ok(ExecuteResponse {
            output: string(&data, "output")?.into(),
            exit_code: data.get("exit_code").and_then(Value::as_i64),
            truncated: data
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    pub async fn upload_files(
        &self,
        entries: &[(String, Vec<u8>)],
    ) -> Result<Vec<UploadResponse>, String> {
        let payload_files = entries
            .iter()
            .map(|(path, data)| json!({"path":path,"data_b64":STANDARD.encode(data)}))
            .collect::<Vec<_>>();
        let data = self
            .transport
            .request(
                "/upload_files",
                json!({"files":payload_files}),
                self.timeout,
            )
            .await?;
        files(&data)?
            .iter()
            .map(|item| {
                Ok(UploadResponse {
                    path: string(item, "path")?.into(),
                    error: item
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect()
    }

    pub async fn put_immutable(
        &self,
        path: &str,
        content: &[u8],
    ) -> Result<ImmutablePublishStatus, String> {
        let data = self
            .transport
            .request(
                "/put_immutable",
                json!({"path":path,"data_b64":STANDARD.encode(content)}),
                self.timeout,
            )
            .await?;
        if data.get("path").and_then(Value::as_str) != Some(path) {
            return Err("Invalid immutable publication response".into());
        }
        let status = data
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| "Invalid immutable publication response".to_string())?;
        ImmutablePublishStatus::parse(status)
    }

    pub async fn download_files(&self, paths: &[String]) -> Result<Vec<DownloadResponse>, String> {
        let data = self
            .transport
            .request("/download_files", json!({"paths":paths}), self.timeout)
            .await?;
        files(&data)?
            .iter()
            .map(|item| {
                let content = item
                    .get("data_b64")
                    .and_then(Value::as_str)
                    .map(|encoded| {
                        STANDARD
                            .decode(encoded)
                            .map_err(|_| "Invalid sandbox file encoding".to_string())
                    })
                    .transpose()?;
                Ok(DownloadResponse {
                    path: string(item, "path")?.into(),
                    content,
                    error: item
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect()
    }

    pub async fn read_evidence(&self, relative: &str) -> Result<Vec<u8>, String> {
        let data = self
            .transport
            .request("/read_evidence", json!({"path": relative}), self.timeout)
            .await?;
        if data.get("path").and_then(Value::as_str) != Some(relative) {
            return Err("Evidence response path mismatch".into());
        }
        let encoded = data
            .get("data_b64")
            .and_then(Value::as_str)
            .ok_or_else(|| "Evidence response is missing bytes".to_string())?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "Invalid evidence encoding".to_string())?;
        if bytes.len() > 1024 * 1024 {
            return Err("Evidence is too large".into());
        }
        Ok(bytes)
    }

    pub async fn read_browser_frame(&self, relative: &str) -> Result<Vec<u8>, String> {
        if !relative.starts_with("evidence/browser/") {
            return Err("Invalid browser frame path".into());
        }
        let data = self
            .transport
            .request(
                "/read_browser_frame",
                json!({"path": relative}),
                self.timeout,
            )
            .await?;
        if data.get("path").and_then(Value::as_str) != Some(relative) {
            return Err("Browser frame response path mismatch".into());
        }
        let encoded = data
            .get("data_b64")
            .and_then(Value::as_str)
            .ok_or_else(|| "Browser frame response is missing bytes".to_string())?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "Invalid browser frame encoding".to_string())?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("Browser frame is too large".into());
        }
        Ok(bytes)
    }

    pub async fn execute_tmux_async(
        &self,
        command: &str,
        session: &str,
        timeout: Option<i64>,
        is_input: bool,
        workspace_path: Option<&str>,
    ) -> Result<String, String> {
        let request_timeout = timeout.map_or(self.timeout, |seconds| seconds as f64 + 10.0);
        let data = self
            .transport
            .request(
                "/execute_tmux",
                json!({"command":command,"session":session,"timeout":timeout,"is_input":is_input,"workspace_path":workspace_path}),
                request_timeout,
            )
            .await?;
        if data.get("background").and_then(Value::as_bool) == Some(true) {
            self.register(
                BackgroundJob::provisional(session, command, workspace_path),
                true,
            )?;
        }
        Ok(string(&data, "output")?.into())
    }

    pub async fn start_background(
        &self,
        command: &str,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<(), String> {
        self.transport
            .request(
                "/start_background",
                json!({"command":command,"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        self.register(
            BackgroundJob::provisional(session, command, workspace_path),
            true,
        )
    }

    pub async fn poll_completion(
        &self,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<Option<BackgroundJob>, String> {
        let data = self
            .transport
            .request(
                "/poll_completion",
                json!({"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        let Some(value) = data.get("job").filter(|value| !value.is_null()) else {
            return Ok(None);
        };
        let job = BackgroundJob::from_daemon(value)?;
        self.register(job.clone(), false)?;
        Ok(Some(job))
    }

    pub async fn kill_session(
        &self,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<(), String> {
        self.transport
            .request(
                "/kill_session",
                json!({"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        self.jobs
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?
            .remove(&mirror_key(session, workspace_path));
        self.observed
            .lock()
            .map_err(|_| "Sandbox job mirror lock failed")?
            .remove(&mirror_key(session, workspace_path));
        Ok(())
    }

    pub async fn read_session_log_diff(
        &self,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<String, String> {
        let data = self
            .transport
            .request(
                "/read_session_log_diff",
                json!({"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        Ok(string(&data, "diff")?.into())
    }

    pub async fn reset_session_log_offset(
        &self,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<(), String> {
        self.transport
            .request(
                "/reset_session_log_offset",
                json!({"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        Ok(())
    }

    pub async fn session_log_path(
        &self,
        session: &str,
        workspace_path: Option<&str>,
    ) -> Result<String, String> {
        let data = self
            .transport
            .request(
                "/session_log_path",
                json!({"session":session,"workspace_path":workspace_path}),
                self.timeout,
            )
            .await?;
        Ok(string(&data, "path")?.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeTransport {
        routes: Mutex<HashMap<String, Value>>,
        calls: Mutex<Vec<(String, Value, f64)>>,
    }

    impl FakeTransport {
        fn new(routes: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
            Self {
                routes: Mutex::new(
                    routes
                        .into_iter()
                        .map(|(path, value)| (path.to_string(), value))
                        .collect(),
                ),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn set(&self, path: &str, value: Value) {
            self.routes
                .lock()
                .expect("routes")
                .insert(path.into(), value);
        }

        fn last(&self) -> (String, Value, f64) {
            self.calls
                .lock()
                .expect("calls")
                .last()
                .expect("call")
                .clone()
        }
    }

    impl SessionRequest for FakeTransport {
        fn request<'a>(
            &'a self,
            path: &'a str,
            body: Value,
            timeout: f64,
        ) -> Fut<'a, Result<Value, String>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .expect("calls")
                    .push((path.into(), body, timeout));
                self.routes
                    .lock()
                    .expect("routes")
                    .get(path)
                    .cloned()
                    .ok_or_else(|| format!("unexpected route {path}"))
            })
        }
    }

    #[test]
    fn workspace_and_mirror_keys_match_recorded_python_cases() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../daemon_workspace_cases.json"))
                .expect("Python cases");
        for case in cases {
            let workspace = case["workspace"].as_str();
            assert_eq!(normalize_workspace(workspace), case["normalized"]);
            assert_eq!(mirror_key("scan", workspace), case["mirror_key"]);
        }
    }

    #[tokio::test]
    async fn route_layer_executes_and_transfers_binary_files() {
        let fake = Arc::new(FakeTransport::new([
            (
                "/execute",
                json!({"output":"files","exit_code":0,"truncated":true}),
            ),
            (
                "/upload_files",
                json!({"files":[{"path":"a.txt"},{"path":"b.bin","error":"permission_denied"}]}),
            ),
            (
                "/download_files",
                json!({"files":[{"path":"a.txt","data_b64":"ZGF0YSBieXRlcw=="},{"path":"missing","error":"file_not_found"}]}),
            ),
        ]));
        let client = SandboxDaemonClient::with_request_transport(fake.clone());
        let result = client.execute("ls", Some(5)).await.expect("execute");
        assert_eq!(result.output, "files");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.truncated);
        assert_eq!(
            fake.last(),
            ("/execute".into(), json!({"command":"ls","timeout":5}), 15.0)
        );
        let stdin_result = client
            .execute_with_stdin("cat", Some(5), b"{\"action\":\"back\"}")
            .await
            .expect("execute stdin");
        assert_eq!(stdin_result.output, "files");
        assert_eq!(
            fake.last(),
            (
                "/execute".into(),
                json!({"command":"cat","timeout":5,"stdin_b64":"eyJhY3Rpb24iOiJiYWNrIn0="}),
                15.0
            )
        );

        let uploaded = client
            .upload_files(&[
                ("a.txt".into(), b"hello".to_vec()),
                ("b.bin".into(), vec![0, 1]),
            ])
            .await
            .expect("upload");
        assert_eq!(uploaded[0].path, "a.txt");
        assert_eq!(uploaded[1].error.as_deref(), Some("permission_denied"));
        let (_, body, _) = fake.last();
        assert_eq!(body["files"][0]["data_b64"], "aGVsbG8=");
        assert_eq!(body["files"][1]["data_b64"], "AAE=");

        let downloaded = client
            .download_files(&["a.txt".into(), "missing".into()])
            .await
            .expect("download");
        assert_eq!(
            downloaded[0].content.as_deref(),
            Some(b"data bytes".as_slice())
        );
        assert_eq!(downloaded[1].error.as_deref(), Some("file_not_found"));
        fake.set(
            "/download_files",
            json!({"files":[{"path":"bad","data_b64":"not base64"}]}),
        );
        assert!(client.download_files(&["bad".into()]).await.is_err());
    }

    #[tokio::test]
    async fn immutable_publication_requires_exact_echo_and_status() {
        let fake = Arc::new(FakeTransport::new([(
            "/put_immutable",
            json!({"path":"/workspace/plan/artifacts/1.json","status":"created"}),
        )]));
        let client = SandboxDaemonClient::with_request_transport(fake.clone());
        let result = client
            .put_immutable("/workspace/plan/artifacts/1.json", b"complete")
            .await
            .expect("create-only publication");
        assert_eq!(result, ImmutablePublishStatus::Created);
        assert_eq!(fake.last().0, "/put_immutable");
        assert_eq!(fake.last().1["data_b64"], "Y29tcGxldGU=");

        fake.set(
            "/put_immutable",
            json!({"path":"/workspace/foreign/private","status":"created"}),
        );
        assert!(
            client
                .put_immutable("/workspace/plan/artifacts/1.json", b"complete")
                .await
                .is_err()
        );
        fake.set(
            "/put_immutable",
            json!({"path":"/workspace/plan/artifacts/1.json","status":"unknown"}),
        );
        assert!(
            client
                .put_immutable("/workspace/plan/artifacts/1.json", b"complete")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn tmux_background_log_and_kill_share_workspace_job_mirror() {
        let fake = Arc::new(FakeTransport::new([
            (
                "/execute_tmux",
                json!({"output":"[BACKGROUND] scan","background":true}),
            ),
            ("/start_background", json!({})),
            (
                "/poll_completion",
                json!({"job":{"session":"scan","key":"daemon-key","command":"nmap","initial_markers":0,"started_at":1.0,"workspace_path":"/workspace/proj","status":"done","exit_code":0,"completed_at":2.0}}),
            ),
            ("/kill_session", json!({})),
            ("/read_session_log_diff", json!({"diff":"+ line"})),
            ("/reset_session_log_offset", json!({})),
            (
                "/session_log_path",
                json!({"path":"/workspace/proj/.sessions/scan.log"}),
            ),
        ]));
        let client = SandboxDaemonClient::with_request_transport(fake.clone());
        let workspace = Some("/workspace/proj");
        assert_eq!(
            client
                .execute_tmux_async("nmap", "scan", Some(3), false, workspace)
                .await
                .expect("tmux"),
            "[BACKGROUND] scan"
        );
        assert_eq!(
            fake.last(),
            (
                "/execute_tmux".into(),
                json!({"command":"nmap","session":"scan","timeout":3,"is_input":false,"workspace_path":"/workspace/proj"}),
                13.0
            )
        );
        assert_eq!(
            client.local_job("scan", workspace).expect("mirror").status,
            "running"
        );
        let job = client
            .poll_completion("scan", workspace)
            .await
            .expect("poll")
            .expect("job");
        assert_eq!(job.status, "done");
        assert_eq!(
            client
                .local_job("scan", workspace)
                .expect("mirror")
                .exit_code,
            Some(0)
        );
        assert_eq!(
            client
                .read_session_log_diff("scan", workspace)
                .await
                .expect("diff"),
            "+ line"
        );
        client
            .reset_session_log_offset("scan", workspace)
            .await
            .expect("reset");
        assert_eq!(
            client
                .session_log_path("scan", workspace)
                .await
                .expect("path"),
            "/workspace/proj/.sessions/scan.log"
        );
        client.kill_session("scan", workspace).await.expect("kill");
        assert!(client.local_job("scan", workspace).is_none());
        client
            .start_background("sleep 1", "other", workspace)
            .await
            .expect("start");
        assert_eq!(
            client
                .local_job("other", workspace)
                .expect("mirror")
                .command,
            "sleep 1"
        );
    }

    #[tokio::test]
    async fn new_job_in_reused_session_clears_previous_consumption() {
        let workspace = Some("/workspace/proj");
        let fake = Arc::new(FakeTransport::new([
            ("/start_background", json!({"ok": true})),
            (
                "/poll_completion",
                json!({"job": {
                    "session": "scan", "key": "scan-key", "command": "first",
                    "initial_markers": 0, "started_at": 1.0,
                    "workspace_path": "/workspace/proj", "status": "done",
                    "exit_code": 0, "completed_at": 2.0
                }}),
            ),
        ]));
        let client = SandboxDaemonClient::with_request_transport(fake.clone());
        client
            .start_background("first", "scan", workspace)
            .await
            .expect("first job");
        client
            .poll_completion("scan", workspace)
            .await
            .expect("first completion");
        client.mark_consumed("scan", workspace).expect("consume");
        assert!(client.local_job("scan", workspace).expect("first").consumed);

        fake.set(
            "/poll_completion",
            json!({"job": {
                "session": "scan", "key": "scan-key", "command": "second",
                "initial_markers": 0, "started_at": 3.0,
                "workspace_path": "/workspace/proj", "status": "done",
                "exit_code": 0, "completed_at": 4.0
            }}),
        );
        client
            .start_background("second", "scan", workspace)
            .await
            .expect("second job");
        assert!(
            !client
                .local_job("scan", workspace)
                .expect("second")
                .consumed
        );
        let second = client
            .poll_completion("scan", workspace)
            .await
            .expect("second completion")
            .expect("second job");
        assert_eq!(second.command, "second");
        assert!(
            !client
                .local_job("scan", workspace)
                .expect("second")
                .consumed
        );
    }
}
