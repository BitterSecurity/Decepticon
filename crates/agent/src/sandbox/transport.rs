//! Admitted OpenShell session transport for the managed Decepticon daemon bridge.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{StreamExt, future::BoxFuture};
use openshell_sdk::{OpenShellClient, raw};
use serde_json::{Value, json};

use crate::sandbox::client::SandboxSessionError;
use crate::work_store::{RuntimeAttachError, RuntimeConflict};

const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_DOWNLOAD_RESPONSE_BYTES: usize = 24 * 1024 * 1024;
const MANAGED_BRIDGE: &str =
    "/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/session_client.py";
const SESSION_PATHS: &[&str] = &[
    "/healthz",
    "/execute",
    "/upload_files",
    "/download_files",
    "/execute_tmux_async",
    "/start_background",
    "/poll_completion",
    "/kill_session",
    "/read_session_log_diff",
    "/reset_session_log_offset",
    "/session_log_path",
];

fn encode_request(path: &str, body: Value, timeout: f64) -> Result<Vec<u8>, String> {
    let route = if path == "/execute_tmux" {
        "/execute_tmux_async"
    } else {
        path
    };
    if !SESSION_PATHS.contains(&route) {
        return Err("Unsupported OpenShell session operation".into());
    }
    if !timeout.is_finite() || !(0.0 < timeout && timeout <= 3600.0) {
        return Err("Invalid OpenShell session timeout".into());
    }
    let wire = serde_json::to_vec(&json!({"path": route, "body": body, "timeout": timeout}))
        .map_err(|_| "Invalid OpenShell session request".to_string())?;
    if wire.len() > MAX_MESSAGE_BYTES {
        return Err("OpenShell session request too large".into());
    }
    Ok(wire)
}

fn response_limit(path: &str) -> usize {
    if path == "/download_files" {
        MAX_DOWNLOAD_RESPONSE_BYTES
    } else {
        MAX_MESSAGE_BYTES
    }
}

fn decode_response(path: &str, stdout: &[u8]) -> Result<Value, String> {
    if stdout.len() > response_limit(path) {
        return Err("OpenShell session response too large".into());
    }
    let envelope: Value = serde_json::from_slice(stdout)
        .map_err(|_| "Invalid OpenShell session response".to_string())?;
    let status = envelope
        .get("status")
        .and_then(Value::as_u64)
        .filter(|code| (200..=599).contains(code))
        .ok_or("Invalid OpenShell session response")?;
    let payload = envelope
        .get("body")
        .filter(|body| body.is_object())
        .ok_or("Invalid OpenShell session response")?;
    if status >= 400 {
        return Err(format!("OpenShell session operation failed: HTTP {status}"));
    }
    Ok(payload.clone())
}

pub(crate) fn finish_openshell_session(
    path: &str,
    exit_code: i32,
    stdout: &[u8],
) -> Result<Value, String> {
    if exit_code != 0 {
        return Err("OpenShell session bridge failed; execution outcome may be unknown".into());
    }
    decode_response(path, stdout)
}

fn io_connect_error<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a std::io::Error> {
    let mut current = Some(error);
    while let Some(err) = current {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            return Some(io);
        }
        current = std::error::Error::source(err);
    }
    None
}

fn tonic_connect_addr(error: &tonic::Status) -> Option<std::net::SocketAddr> {
    let debug = format!("{error:?}");
    let rest = debug.split_once("ConnectError(\"tcp connect error\", ")?.1;
    rest.split_once(", ")?.0.parse().ok()
}

fn grpc_resolved_target(addr: std::net::SocketAddr) -> String {
    match addr {
        std::net::SocketAddr::V4(addr) => format!("ipv4:{}:{}", addr.ip(), addr.port()),
        std::net::SocketAddr::V6(addr) => format!("ipv6:%5B{}%5D:{}", addr.ip(), addr.port()),
    }
}

fn grpc_connect_strerror(error: &std::io::Error) -> String {
    let display = error.to_string();
    match error.raw_os_error() {
        Some(code) => display
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(display.as_str())
            .trim_end_matches('.')
            .to_string(),
        None => display,
    }
}

fn python_gateway_connect_details(addr: std::net::SocketAddr, error: &std::io::Error) -> String {
    let target = grpc_resolved_target(addr);
    #[cfg(windows)]
    {
        let code = error.raw_os_error().unwrap_or(0);
        let mut message = grpc_connect_strerror(error);
        if !message.ends_with("\r\n") {
            message.push_str("\r\n");
        }
        format!(
            "failed to connect to all addresses; last error: UNAVAILABLE: {target}: WSAGetOverlappedResult: Connection refused ({message} -- {code})"
        )
    }
    #[cfg(not(windows))]
    {
        format!(
            "failed to connect to all addresses; last error: UNKNOWN: {target}: Failed to connect to remote host: {}",
            grpc_connect_strerror(error)
        )
    }
}

fn python_gatewayerror_message(details: &str) -> String {
    format!(
        "<_MultiThreadedRendezvous of RPC that terminated with:\n\tstatus = StatusCode.UNAVAILABLE\n\tdetails = \"{details}\"\n\tdebug_error_string = \"UNAVAILABLE:{details}\"\n>"
    )
}

fn python_openshell_gateway_crash(error: &tonic::Status) -> Option<String> {
    let io = io_connect_error(error)?;
    let addr = tonic_connect_addr(error)?;
    Some(python_gatewayerror_message(
        &python_gateway_connect_details(addr, io),
    ))
}

#[derive(Debug, Eq, PartialEq)]
enum ExecFailure {
    Attach(RuntimeAttachError),
    Gateway(String),
}

impl ExecFailure {
    fn is_ambiguous(&self) -> bool {
        matches!(self, Self::Attach(RuntimeAttachError::AmbiguousExecOutcome))
    }

    fn into_attach(self) -> RuntimeAttachError {
        match self {
            Self::Attach(error) => error,
            Self::Gateway(_) => RuntimeAttachError::AmbiguousExecOutcome,
        }
    }

    fn into_session(self) -> SandboxSessionError {
        match self {
            Self::Attach(error) => SandboxSessionError::sandbox(error.to_string()),
            Self::Gateway(message) => SandboxSessionError::gateway(message),
        }
    }
}

impl From<RuntimeAttachError> for ExecFailure {
    fn from(error: RuntimeAttachError) -> Self {
        Self::Attach(error)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenShellAdmission {
    pub binding_id: String,
    pub sandbox_id: String,
    pub workspace: String,
    pub runtime_generation: String,
    pub approval_hash: String,
    pub effective_policy_hash: String,
    pub expires_at: f64,
    pub ready: bool,
}

impl OpenShellAdmission {
    fn complete(&self) -> bool {
        self.ready
            && self.expires_at.is_finite()
            && [
                &self.binding_id,
                &self.sandbox_id,
                &self.workspace,
                &self.runtime_generation,
                &self.approval_hash,
                &self.effective_policy_hash,
            ]
            .iter()
            .all(|field| !field.is_empty())
    }

    fn same_identity(&self, other: &Self) -> bool {
        self.binding_id == other.binding_id
            && self.sandbox_id == other.sandbox_id
            && self.workspace == other.workspace
            && self.runtime_generation == other.runtime_generation
            && self.approval_hash == other.approval_hash
            && self.effective_policy_hash == other.effective_policy_hash
            && self.ready == other.ready
    }
}

pub type AdmissionReader =
    Arc<dyn Fn() -> BoxFuture<'static, Result<OpenShellAdmission, String>> + Send + Sync>;
pub type WorkAdmissionReader = Arc<
    dyn Fn() -> BoxFuture<'static, Result<OpenShellAdmission, RuntimeAttachError>> + Send + Sync,
>;

/// The host must supply a reader of trusted binding state, including policy ACK,
/// revocation, and ownership. Graph state or an agent workspace is insufficient.
pub struct OpenShellTransport {
    client: OpenShellClient,
    sandbox_name: String,
    guard: TransportGuard,
}

enum TransportGuard {
    Legacy(AdmissionGuard),
    Work(WorkAdmissionGuard),
}

struct WorkAdmissionGuard {
    expected: OpenShellAdmission,
    current: WorkAdmissionReader,
    closed: AtomicBool,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct GuardedExecResult {
    pub stdout: Vec<u8>,
    pub exit_code: i32,
}

struct AdmissionGuard {
    admission: tokio::sync::Mutex<OpenShellAdmission>,
    current_admission: AdmissionReader,
    renew_admission: Option<AdmissionReader>,
    closed: AtomicBool,
}

impl OpenShellTransport {
    pub async fn new(
        client: OpenShellClient,
        sandbox_name: String,
        admission: OpenShellAdmission,
        current_admission: AdmissionReader,
        renew_admission: Option<AdmissionReader>,
    ) -> Result<Self, String> {
        if sandbox_name.is_empty() {
            return Err("OpenShell sandbox name is missing".into());
        }
        Ok(Self {
            client,
            sandbox_name,
            guard: TransportGuard::Legacy(
                AdmissionGuard::new(admission, current_admission, renew_admission).await?,
            ),
        })
    }

    pub async fn new_for_work(
        client: OpenShellClient,
        sandbox_name: String,
        admission: OpenShellAdmission,
        current_admission: WorkAdmissionReader,
    ) -> Result<Self, RuntimeAttachError> {
        if sandbox_name.is_empty() {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        let guard = WorkAdmissionGuard {
            expected: admission,
            current: current_admission,
            closed: AtomicBool::new(false),
        };
        guard.check().await?;
        Ok(Self {
            client,
            sandbox_name,
            guard: TransportGuard::Work(guard),
        })
    }

    pub fn close(&self) {
        match &self.guard {
            TransportGuard::Legacy(guard) => guard.closed.store(true, Ordering::Release),
            TransportGuard::Work(guard) => guard.closed.store(true, Ordering::Release),
        }
    }

    /// Execute exactly once: an SDK error may follow a successful mutation.
    pub async fn request(&self, path: &str, body: Value, timeout: f64) -> Result<Value, String> {
        self.request_session(path, body, timeout)
            .await
            .map_err(|error| error.message().to_string())
    }

    pub(crate) async fn request_session(
        &self,
        path: &str,
        body: Value,
        timeout: f64,
    ) -> Result<Value, SandboxSessionError> {
        let wire = encode_request(path, body, timeout).map_err(SandboxSessionError::sandbox)?;
        let result = self
            .exec_session(
                vec![
                    "/usr/bin/python3".into(),
                    "-I".into(),
                    MANAGED_BRIDGE.into(),
                ],
                wire,
                Duration::from_secs(timeout.ceil() as u64 + 10),
                response_limit(path),
            )
            .await
            .map_err(ExecFailure::into_session)?;
        finish_openshell_session(path, result.exit_code, &result.stdout)
            .map_err(SandboxSessionError::sandbox)
    }

    pub async fn request_typed(
        &self,
        path: &str,
        body: Value,
        timeout: f64,
    ) -> Result<Value, RuntimeAttachError> {
        let wire = encode_request(path, body, timeout)
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol))?;
        let result = self
            .exec_guarded(
                vec![
                    "/usr/bin/python3".into(),
                    "-I".into(),
                    MANAGED_BRIDGE.into(),
                ],
                wire,
                Duration::from_secs(timeout.ceil() as u64 + 10),
                response_limit(path),
            )
            .await?;
        if result.exit_code != 0 {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::DaemonProtocol,
            ));
        }
        decode_response(path, &result.stdout)
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol))
    }

    pub(crate) async fn exec_guarded(
        &self,
        command: Vec<String>,
        stdin: Vec<u8>,
        execution_timeout: Duration,
        output_limit: usize,
    ) -> Result<GuardedExecResult, RuntimeAttachError> {
        self.exec_session(command, stdin, execution_timeout, output_limit)
            .await
            .map_err(ExecFailure::into_attach)
    }

    async fn exec_session(
        &self,
        command: Vec<String>,
        stdin: Vec<u8>,
        execution_timeout: Duration,
        output_limit: usize,
    ) -> Result<GuardedExecResult, ExecFailure> {
        guarded_exec_sequence(
            async { self.check_work_admission().await.map_err(ExecFailure::from) },
            async {
                self.client
                    .raw_grpc_fresh()
                    .await
                    .map_err(|_| ExecFailure::Attach(RuntimeAttachError::GatewayUnavailable))
            },
            async { self.check_work_admission().await.map_err(ExecFailure::from) },
            |mut grpc, admission| async move {
                let request = raw::ExecSandboxRequest {
                    request_id: String::new(),
                    sandbox: self.sandbox_name.clone(),
                    workspace_scope: Some(raw::proto::workspace_selector(&admission.workspace)),
                    command,
                    workdir: String::new(),
                    environment: Default::default(),
                    execution_timeout: Some(prost_types::Duration {
                        seconds: execution_timeout.as_secs() as i64,
                        nanos: 0,
                    }),
                    stdin,
                    tty: false,
                    cols: 0,
                    rows: 0,
                    no_login_shell: true,
                };
                let execution = async {
                    let mut stream = grpc
                        .exec_sandbox(request)
                        .await
                        .map_err(|error| {
                            python_openshell_gateway_crash(&error).map_or(
                                ExecFailure::Attach(RuntimeAttachError::AmbiguousExecOutcome),
                                ExecFailure::Gateway,
                            )
                        })?
                        .into_inner();
                    let mut stdout = Vec::new();
                    let mut exit_code = None;
                    while let Some(event) = stream.next().await {
                        let event = event.map_err(|_| {
                            ExecFailure::Attach(RuntimeAttachError::AmbiguousExecOutcome)
                        })?;
                        match event.payload {
                            Some(raw::proto::exec_sandbox_event::Payload::Stdout(chunk)) => {
                                if chunk.data.len() > output_limit.saturating_sub(stdout.len()) {
                                    return Err(ExecFailure::Attach(
                                        RuntimeAttachError::AmbiguousExecOutcome,
                                    ));
                                }
                                stdout.extend_from_slice(&chunk.data);
                            }
                            Some(raw::proto::exec_sandbox_event::Payload::Exit(exit)) => {
                                exit_code = Some(exit.exit_code);
                            }
                            _ => {}
                        }
                    }
                    Ok::<GuardedExecResult, ExecFailure>(GuardedExecResult {
                        stdout,
                        exit_code: exit_code.ok_or(ExecFailure::Attach(
                            RuntimeAttachError::AmbiguousExecOutcome,
                        ))?,
                    })
                };
                tokio::time::timeout(execution_timeout + Duration::from_secs(5), execution)
                    .await
                    .map_err(|_| ExecFailure::Attach(RuntimeAttachError::AmbiguousExecOutcome))
                    .and_then(|result| result)
            },
            || async { self.check_work_admission().await.map_err(ExecFailure::from) },
            ExecFailure::is_ambiguous,
        )
        .await
    }

    async fn check_work_admission(&self) -> Result<OpenShellAdmission, RuntimeAttachError> {
        match &self.guard {
            TransportGuard::Legacy(guard) => guard
                .check_admission()
                .await
                .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::PathIntent)),
            TransportGuard::Work(guard) => guard.check().await,
        }
    }
}

async fn guarded_exec_sequence<E, C, I, A, B, D, DFuture, P, PFuture>(
    initial_check: I,
    acquire: A,
    before_dispatch: B,
    dispatch: D,
    postcheck: P,
    is_ambiguous: fn(&E) -> bool,
) -> Result<GuardedExecResult, E>
where
    I: Future<Output = Result<OpenShellAdmission, E>>,
    A: Future<Output = Result<C, E>>,
    B: Future<Output = Result<OpenShellAdmission, E>>,
    D: FnOnce(C, OpenShellAdmission) -> DFuture,
    DFuture: Future<Output = Result<GuardedExecResult, E>>,
    P: FnOnce() -> PFuture,
    PFuture: Future<Output = Result<OpenShellAdmission, E>>,
{
    initial_check.await?;
    let client = acquire.await?;
    let admission = before_dispatch.await?;
    let execution = dispatch(client, admission).await;
    let postcheck = postcheck().await.map(|_| ());
    resolve_guarded_exec(execution, postcheck, is_ambiguous)
}

fn resolve_guarded_exec<E>(
    execution: Result<GuardedExecResult, E>,
    postcheck: Result<(), E>,
    is_ambiguous: fn(&E) -> bool,
) -> Result<GuardedExecResult, E> {
    match (execution, postcheck) {
        (Err(error), _) if is_ambiguous(&error) => Err(error),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(result), Ok(())) => Ok(result),
    }
}

impl WorkAdmissionGuard {
    async fn check(&self) -> Result<OpenShellAdmission, RuntimeAttachError> {
        if self.closed.load(Ordering::Acquire) || !self.expected.complete() {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        let current = (self.current)().await?;
        if self.closed.load(Ordering::Acquire) || current != self.expected || !current.complete() {
            self.closed.store(true, Ordering::Release);
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .as_secs_f64();
        if now >= current.expires_at {
            self.closed.store(true, Ordering::Release);
            return Err(RuntimeAttachError::AuthorizationNotLive);
        }
        Ok(current)
    }
}

impl AdmissionGuard {
    async fn new(
        admission: OpenShellAdmission,
        current_admission: AdmissionReader,
        renew_admission: Option<AdmissionReader>,
    ) -> Result<Self, String> {
        let guard = Self {
            admission: tokio::sync::Mutex::new(admission),
            current_admission,
            renew_admission,
            closed: AtomicBool::new(false),
        };
        guard.check_admission().await?;
        Ok(guard)
    }

    async fn check_admission(&self) -> Result<OpenShellAdmission, String> {
        let mut expected = self.admission.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        if !expected.complete() {
            return Err("OpenShell execution admission is incomplete".into());
        }
        let current = (self.current_admission)()
            .await
            .map_err(|_| "OpenShell execution admission changed or was revoked".to_string())?;
        if self.closed.load(Ordering::Acquire) {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "OpenShell clock unavailable".to_string())?
            .as_secs_f64();
        if current != *expected
            && (!expected.same_identity(&current)
                || !current.complete()
                || current.expires_at <= expected.expires_at)
        {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        if current != *expected || now >= expected.expires_at {
            let renewal_error = "OpenShell execution admission renewal is unavailable";
            let callback = match &self.renew_admission {
                Some(callback) => callback,
                None if current == *expected => {
                    return Err("OpenShell execution admission is not ready or has expired".into());
                }
                None => {
                    return Err("OpenShell execution admission changed or was revoked".into());
                }
            };
            let renewed: Result<OpenShellAdmission, String> = async {
                let successor = callback().await?;
                let observed = (self.current_admission)().await?;
                let checked_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| "OpenShell clock unavailable".to_string())?
                    .as_secs_f64();
                if !successor.complete()
                    || !expected.same_identity(&successor)
                    || successor.expires_at <= expected.expires_at
                    || successor != observed
                    || checked_at >= successor.expires_at
                    || self.closed.load(Ordering::Acquire)
                {
                    return Err(renewal_error.into());
                }
                Ok(successor)
            }
            .await;
            match renewed {
                Ok(successor) => *expected = successor,
                Err(_) => {
                    self.closed.store(true, Ordering::Release);
                    return Err(renewal_error.into());
                }
            }
        }
        let checked_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "OpenShell clock unavailable".to_string())?
            .as_secs_f64();
        if checked_at >= expected.expires_at {
            return Err("OpenShell execution admission is not ready or has expired".into());
        }
        if self.closed.load(Ordering::Acquire) {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        Ok(expected.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::{RuntimeAttachError, RuntimeConflict};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    fn reader(current: Arc<Mutex<OpenShellAdmission>>) -> AdmissionReader {
        Arc::new(move || {
            let current = current.clone();
            Box::pin(async move { Ok(current.lock().expect("state").clone()) })
        })
    }

    fn runtime_attach_ambiguous(error: &RuntimeAttachError) -> bool {
        matches!(error, RuntimeAttachError::AmbiguousExecOutcome)
    }

    fn receipt() -> OpenShellAdmission {
        OpenShellAdmission {
            binding_id: "binding".into(),
            sandbox_id: "sandbox".into(),
            workspace: "workspace".into(),
            runtime_generation: "generation".into(),
            approval_hash: "approved".into(),
            effective_policy_hash: "effective".into(),
            expires_at: 2_000_000_000.0,
            ready: true,
        }
    }

    #[test]
    fn admission_requires_identity_and_finite_expiry() {
        let mut receipt = OpenShellAdmission {
            binding_id: "binding".into(),
            sandbox_id: "sandbox".into(),
            workspace: "workspace".into(),
            runtime_generation: "generation".into(),
            approval_hash: "approved".into(),
            effective_policy_hash: "effective".into(),
            expires_at: 2_000_000_000.0,
            ready: true,
        };
        assert!(receipt.complete());
        receipt.approval_hash.clear();
        assert!(!receipt.complete());
        receipt.approval_hash = "approved".into();
        receipt.expires_at = f64::NAN;
        assert!(!receipt.complete());
    }

    #[test]
    fn renewal_cannot_change_policy_identity() {
        let old = receipt();
        let mut new = old.clone();
        new.expires_at += 60.0;
        assert!(old.same_identity(&new));
        new.effective_policy_hash = "other policy".into();
        assert!(!old.same_identity(&new));
    }

    #[tokio::test]
    async fn revoked_policy_stops_before_any_session_call() {
        let original = receipt();
        let current = Arc::new(Mutex::new(original.clone()));
        let guard = AdmissionGuard::new(original, reader(current.clone()), None)
            .await
            .expect("admitted");
        current.lock().expect("state").effective_policy_hash = "revoked".into();
        assert!(
            guard
                .check_admission()
                .await
                .expect_err("revoked")
                .contains("revoked")
        );
    }

    #[tokio::test]
    async fn trusted_renewal_only_extends_the_same_receipt() {
        let original = receipt();
        let current = Arc::new(Mutex::new(original.clone()));
        let renew = {
            let original = original.clone();
            Arc::new(move || {
                let original = original.clone();
                Box::pin(async move {
                    let mut unobserved = original;
                    unobserved.expires_at += 120.0;
                    Ok(unobserved)
                }) as BoxFuture<'static, Result<OpenShellAdmission, String>>
            }) as AdmissionReader
        };
        let guard = AdmissionGuard::new(original.clone(), reader(current.clone()), Some(renew))
            .await
            .expect("admitted");
        current.lock().expect("state").expires_at += 60.0;
        // The host has published one successor; the callback cannot return
        // a different receipt that the trusted reader has not observed.
        assert!(guard.check_admission().await.is_err());
        assert!(guard.closed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn accepted_successor_is_visible_after_trusted_renewal() {
        let original = receipt();
        let current = Arc::new(Mutex::new(original.clone()));
        let guard = AdmissionGuard::new(
            original.clone(),
            reader(current.clone()),
            Some(reader(current.clone())),
        )
        .await
        .expect("admitted");
        current.lock().expect("state").expires_at += 60.0;
        assert_eq!(
            guard.check_admission().await.expect("renewed").expires_at,
            original.expires_at + 60.0
        );
    }

    #[tokio::test]
    async fn closure_during_live_admission_read_prevents_execution() {
        let original = receipt();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let read: AdmissionReader = Arc::new({
            let original = original.clone();
            let calls = calls.clone();
            let entered = entered.clone();
            let resume = resume.clone();
            move || {
                let original = original.clone();
                let calls = calls.clone();
                let entered = entered.clone();
                let resume = resume.clone();
                Box::pin(async move {
                    if calls.fetch_add(1, Ordering::AcqRel) > 0 {
                        entered.notify_one();
                        resume.notified().await;
                    }
                    Ok(original)
                })
            }
        });
        let guard = Arc::new(
            AdmissionGuard::new(original, read, None)
                .await
                .expect("admitted"),
        );
        let checking = {
            let guard = guard.clone();
            tokio::spawn(async move { guard.check_admission().await })
        };
        entered.notified().await;
        guard.closed.store(true, Ordering::Release);
        resume.notify_one();
        assert!(checking.await.expect("task").is_err());
    }

    #[test]
    fn bridge_request_rejects_unlisted_routes_and_unbounded_timeouts() {
        let wire = encode_request("/execute_tmux", json!({"command": "echo hi"}), 10.0)
            .expect("allowed bridge request");
        let request: Value = serde_json::from_slice(&wire).expect("JSON request");
        assert_eq!(request["path"], "/execute_tmux_async");
        assert_eq!(request["body"]["command"], "echo hi");
        assert!(encode_request("/private", json!({}), 10.0).is_err());
        assert!(encode_request("/execute", json!({}), f64::NAN).is_err());
        assert!(encode_request("/execute", json!({}), 3601.0).is_err());
    }

    #[test]
    fn bridge_response_accepts_only_bounded_object_envelopes() {
        assert_eq!(
            decode_response("/execute", br#"{"status":200,"body":{"exit_code":7}}"#)
                .expect("valid bridge response")["exit_code"],
            7
        );
        assert!(decode_response("/execute", br#"{"status":200,"body":[]}"#).is_err());
        assert!(decode_response("/execute", br#"{"status":true,"body":{}}"#).is_err());
        assert!(decode_response("/execute", br#"{"status":600,"body":{}}"#).is_err());
        assert!(
            decode_response("/execute", br#"{"status":500,"body":{"token":"secret"}}"#)
                .expect_err("HTTP error must be sanitized")
                .contains("HTTP 500")
        );
    }

    #[test]
    fn session_finish_keeps_python_openshell_http_500_and_bridge_messages() {
        assert_eq!(
            finish_openshell_session(
                "/execute_tmux",
                0,
                br#"{"status":500,"body":{"token":"secret"}}"#,
            )
            .expect_err("HTTP 500"),
            "OpenShell session operation failed: HTTP 500"
        );
        assert_eq!(
            finish_openshell_session("/execute_tmux", 1, b"{}").expect_err("bridge"),
            "OpenShell session bridge failed; execution outcome may be unknown"
        );
        assert_ne!(
            RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol).to_string(),
            "OpenShell session operation failed: HTTP 500"
        );
    }

    #[test]
    fn download_response_has_room_for_a_bounded_kg_artifact() {
        let encoded_artifact = 4 * (16_usize * 1024 * 1024).div_ceil(3);
        assert!(response_limit("/download_files") >= encoded_artifact + 64 * 1024);
        assert_eq!(response_limit("/execute"), MAX_MESSAGE_BYTES);
        let payload = format!(
            "{{\"status\":200,\"body\":{{\"files\":[{{\"data_b64\":\"{}\"}}]}}}}",
            "A".repeat(MAX_MESSAGE_BYTES)
        );
        assert!(decode_response("/execute", payload.as_bytes()).is_err());
        assert!(decode_response("/download_files", payload.as_bytes()).is_ok());
    }

    #[test]
    fn guarded_exec_preserves_dispatch_ambiguity_over_postcheck_failure() {
        let ambiguity = resolve_guarded_exec(
            Err(RuntimeAttachError::AmbiguousExecOutcome),
            Err(RuntimeAttachError::AuthorizationNotLive),
            runtime_attach_ambiguous,
        );
        assert_eq!(ambiguity, Err(RuntimeAttachError::AmbiguousExecOutcome));

        let exact = GuardedExecResult {
            stdout: b"exact".to_vec(),
            exit_code: 0,
        };
        let changed = resolve_guarded_exec(
            Ok(exact),
            Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            )),
            runtime_attach_ambiguous,
        );
        assert!(matches!(
            changed,
            Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity
            ))
        ));
    }

    #[tokio::test]
    async fn guarded_sequence_never_dispatches_before_both_checks_and_always_postchecks_after() {
        let acquire_calls = Arc::new(AtomicUsize::new(0));
        let before_calls = Arc::new(AtomicUsize::new(0));
        let dispatch_calls = Arc::new(AtomicUsize::new(0));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let result = guarded_exec_sequence(
            async { Ok(receipt()) },
            {
                let calls = acquire_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err::<(), _>(RuntimeAttachError::GatewayUnavailable)
                }
            },
            {
                let calls = before_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(receipt())
                }
            },
            {
                let calls = dispatch_calls.clone();
                move |(), _| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(GuardedExecResult {
                        stdout: Vec::new(),
                        exit_code: 0,
                    })
                }
            },
            {
                let calls = post_calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(receipt())
                }
            },
            runtime_attach_ambiguous,
        )
        .await;
        assert_eq!(result, Err(RuntimeAttachError::GatewayUnavailable));
        assert_eq!(acquire_calls.load(Ordering::SeqCst), 1);
        assert_eq!(before_calls.load(Ordering::SeqCst), 0);
        assert_eq!(dispatch_calls.load(Ordering::SeqCst), 0);
        assert_eq!(post_calls.load(Ordering::SeqCst), 0);

        let dispatch_calls = Arc::new(AtomicUsize::new(0));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let result = guarded_exec_sequence(
            async { Ok(receipt()) },
            async { Ok(()) },
            async { Ok(receipt()) },
            {
                let calls = dispatch_calls.clone();
                move |(), _| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(RuntimeAttachError::AmbiguousExecOutcome)
                }
            },
            {
                let calls = post_calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(RuntimeAttachError::AuthorizationNotLive)
                }
            },
            runtime_attach_ambiguous,
        )
        .await;
        assert_eq!(result, Err(RuntimeAttachError::AmbiguousExecOutcome));
        assert_eq!(dispatch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(post_calls.load(Ordering::SeqCst), 1);

        let dispatch_calls = Arc::new(AtomicUsize::new(0));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let result = guarded_exec_sequence(
            async { Ok(receipt()) },
            async { Ok(()) },
            async { Err(RuntimeAttachError::AuthorizationNotLive) },
            {
                let calls = dispatch_calls.clone();
                move |(), _| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(GuardedExecResult {
                        stdout: Vec::new(),
                        exit_code: 0,
                    })
                }
            },
            {
                let calls = post_calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(receipt())
                }
            },
            runtime_attach_ambiguous,
        )
        .await;
        assert_eq!(result, Err(RuntimeAttachError::AuthorizationNotLive));
        assert_eq!(dispatch_calls.load(Ordering::SeqCst), 0);
        assert_eq!(post_calls.load(Ordering::SeqCst), 0);
    }
}
