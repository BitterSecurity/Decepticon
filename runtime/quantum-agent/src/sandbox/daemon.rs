//! Start the retained session daemon inside a verified OpenShell workload.

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::StreamExt;
use openshell_sdk::{OpenShellClient, raw};
use serde_json::{Value, json};

use super::admission::{check_approval_hash, verify_live_runtime};
use super::policy::compiled_to_proto;
use super::roe::{WorkspacePolicy, sandbox_binding_digest, sandbox_name};
use super::transport::OpenShellTransport;
use crate::work_store::{RuntimeAttachError, RuntimeConflict};

const MANAGED_START: &str =
    "/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/managed_start.py";
const MANAGED_BRIDGE: &str =
    "/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/session_client.py";
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(500);

struct ExecResult {
    stdout: Vec<u8>,
    exit_code: i32,
}

/// One raw authenticated exec attempt. A failed stream can follow a
/// successful command, so retrying this mutation would be unsafe.
async fn exec_once(
    client: &OpenShellClient,
    sandbox: &str,
    workspace: &str,
    command: Vec<String>,
    stdin: Vec<u8>,
) -> Result<ExecResult, String> {
    if stdin.len() > MAX_MESSAGE_BYTES {
        return Err("Approved scope exceeds the session message limit".into());
    }
    let request = raw::ExecSandboxRequest {
        sandbox: sandbox.into(),
        workspace_scope: Some(raw::proto::workspace_selector(workspace)),
        command,
        stdin,
        no_login_shell: true,
        execution_timeout: Some(prost_types::Duration {
            seconds: EXEC_TIMEOUT.as_secs() as i64,
            nanos: 0,
        }),
        ..Default::default()
    };
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .map_err(|_| "OpenShell daemon authentication unavailable".to_string())?;
    let execution = async {
        let mut stream = grpc
            .exec_sandbox(request)
            .await
            .map_err(|_| "OpenShell daemon command failed; outcome may be unknown".to_string())?
            .into_inner();
        let mut stdout = Vec::new();
        let mut exit_code = None;
        while let Some(event) = stream.next().await {
            let event = event.map_err(|_| {
                "OpenShell daemon command failed; outcome may be unknown".to_string()
            })?;
            match event.payload {
                Some(raw::proto::exec_sandbox_event::Payload::Stdout(chunk)) => {
                    if chunk.data.len() > MAX_MESSAGE_BYTES - stdout.len() {
                        return Err("OpenShell daemon response too large".into());
                    }
                    stdout.extend_from_slice(&chunk.data);
                }
                Some(raw::proto::exec_sandbox_event::Payload::Exit(exit)) => {
                    exit_code = Some(exit.exit_code);
                }
                _ => {}
            }
        }
        Ok(ExecResult {
            stdout,
            exit_code: exit_code.ok_or("OpenShell daemon command returned no exit status")?,
        })
    };
    tokio::time::timeout(EXEC_TIMEOUT + Duration::from_secs(5), execution)
        .await
        .map_err(|_| "OpenShell daemon command timed out; outcome may be unknown".to_string())?
}

fn startup_identity(stdout: &[u8]) -> Result<(u64, String), String> {
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|_| "OpenShell session daemon returned invalid startup identity".to_string())?;
    let pid = value
        .get("pid")
        .and_then(Value::as_u64)
        .filter(|pid| *pid > 1)
        .ok_or("OpenShell session daemon returned invalid startup identity")?;
    let start = value
        .get("start")
        .and_then(Value::as_str)
        .filter(|start| !start.is_empty())
        .ok_or("OpenShell session daemon returned invalid startup identity")?;
    if value.get("reused").and_then(Value::as_bool).is_none() {
        return Err("OpenShell session daemon returned invalid startup identity".into());
    }
    Ok((pid, start.into()))
}

fn ready_response(stdout: &[u8], pid: u64, start: &str) -> Result<bool, String> {
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|_| "OpenShell session daemon returned invalid readiness".to_string())?;
    if value == json!({"status": 200, "body": {"status": "ok", "pid": pid, "start": start}}) {
        return Ok(true);
    }
    if matches!(value.get("status").and_then(Value::as_u64), Some(401 | 403)) {
        return Err("OpenShell session daemon refused readiness authentication".into());
    }
    Ok(false)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedDaemonIdentity {
    pub pid: u64,
    pub start: String,
}

fn daemon_protocol() -> RuntimeAttachError {
    RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol)
}

pub async fn guarded_daemon_health(
    transport: &OpenShellTransport,
    identity: &ManagedDaemonIdentity,
) -> Result<(), RuntimeAttachError> {
    let response = transport.request_typed("/healthz", json!({}), 3.0).await?;
    if response == json!({"status": "ok", "pid": identity.pid, "start": identity.start}) {
        Ok(())
    } else {
        Err(daemon_protocol())
    }
}

pub async fn start_managed_daemon_in_sandbox(
    transport: &OpenShellTransport,
    approved_roe: &[u8],
    approval_hash: &str,
) -> Result<ManagedDaemonIdentity, RuntimeAttachError> {
    let wire = serde_json::to_vec(&json!({
        "roe_b64": STANDARD.encode(approved_roe),
        "roe_sha256": approval_hash,
    }))
    .map_err(|_| daemon_protocol())?;
    let started = transport
        .exec_guarded(
            vec!["/usr/bin/python3".into(), "-I".into(), MANAGED_START.into()],
            wire,
            EXEC_TIMEOUT,
            MAX_MESSAGE_BYTES,
        )
        .await?;
    if started.exit_code != 0 {
        return Err(daemon_protocol());
    }
    let (pid, start) = startup_identity(&started.stdout).map_err(|_| daemon_protocol())?;
    let identity = ManagedDaemonIdentity { pid, start };
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        match guarded_daemon_health(transport, &identity).await {
            Ok(()) => return Ok(identity),
            Err(RuntimeAttachError::Conflict(RuntimeConflict::DaemonProtocol))
                if tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(READY_POLL).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// This bridge belongs to the retained Python sandbox image. Replace it
/// together with that image when the sandbox daemon itself is ported.
pub async fn start_managed_daemon(
    client: &OpenShellClient,
    workspace: &str,
    policy: &WorkspacePolicy,
) -> Result<(), String> {
    let local_path = policy
        .workspace
        .to_str()
        .ok_or("OpenShell workspace path is not UTF-8")?;
    let name = sandbox_name(
        local_path,
        &policy.compiled.canonical_hash,
        &policy.approval_hash,
    )?;
    let digest = sandbox_binding_digest(
        local_path,
        &policy.compiled.canonical_hash,
        &policy.approval_hash,
    )?;
    let compiled = compiled_to_proto(&policy.compiled)?;
    let roe_path = policy.workspace.join("plan/roe.json");
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    verify_live_runtime(client, &name, workspace, &digest, &compiled).await?;
    let wire = serde_json::to_vec(&json!({
        "roe_b64": STANDARD.encode(&policy.approved_roe),
        "roe_sha256": policy.approval_hash,
    }))
    .map_err(|_| "Approved scope cannot be encoded".to_string())?;
    let started = exec_once(
        client,
        &name,
        workspace,
        vec!["/usr/bin/python3".into(), "-I".into(), MANAGED_START.into()],
        wire,
    )
    .await?;
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    if started.exit_code != 0 {
        return Err("OpenShell session daemon failed to start".into());
    }
    let (pid, start) = startup_identity(&started.stdout)?;
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        let health = exec_once(
            client,
            &name,
            workspace,
            vec![
                "/usr/bin/python3".into(),
                "-I".into(),
                MANAGED_BRIDGE.into(),
            ],
            serde_json::to_vec(&json!({"path": "/healthz", "body": {}, "timeout": 3}))
                .map_err(|_| "OpenShell health request cannot be encoded".to_string())?,
        )
        .await?;
        if health.exit_code == 0 && ready_response(&health.stdout, pid, &start)? {
            check_approval_hash(&roe_path, &policy.approval_hash)?;
            verify_live_runtime(client, &name, workspace, &digest, &compiled).await?;
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("OpenShell session daemon did not become ready".into());
        }
        tokio::time::sleep(READY_POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_and_readiness_require_the_same_daemon_identity() {
        let (pid, start) = startup_identity(br#"{"pid":42,"start":"born","reused":false}"#)
            .expect("startup identity");
        assert!(
            ready_response(
                br#"{"status":200,"body":{"status":"ok","pid":42,"start":"born"}}"#,
                pid,
                &start
            )
            .expect("ready")
        );
        assert!(
            !ready_response(
                br#"{"status":200,"body":{"status":"ok","pid":43,"start":"born"}}"#,
                pid,
                &start
            )
            .expect("different daemon")
        );
        assert!(startup_identity(br#"{"pid":1,"start":"born","reused":false}"#).is_err());
        assert!(startup_identity(br#"{"pid":42,"start":"born"}"#).is_err());
        assert!(ready_response(br#"{"status":401,"body":{}}"#, pid, &start).is_err());
    }
}
