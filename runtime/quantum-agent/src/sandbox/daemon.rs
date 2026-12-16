//! Start the retained session daemon inside a verified OpenShell workload.

use std::{future::Future, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::StreamExt;
use openshell_sdk::{OpenShellClient, raw};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::admission::{check_approval_hash, verify_live_runtime};
use super::policy::compiled_to_proto;
use super::roe::{WorkspacePolicy, sandbox_binding_digest, sandbox_name};

const MANAGED_START: &str =
    "/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/managed_start.py";
const MANAGED_BRIDGE: &str =
    "/usr/local/lib/decepticon-sandbox/decepticon_sandbox/server/session_client.py";
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const EXEC_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(500);

#[derive(Debug)]
struct ExecResult {
    stdout: Vec<u8>,
    exit_code: i32,
}

async fn guarded_command<G, GF, A, AF, C, E, EF>(
    guard: &G,
    acquire: A,
    execute: E,
) -> Result<ExecResult, String>
where
    G: Fn() -> GF,
    GF: Future<Output = Result<(), String>>,
    A: FnOnce() -> AF,
    AF: Future<Output = Result<C, String>>,
    E: FnOnce(C) -> EF,
    EF: Future<Output = Result<ExecResult, String>>,
{
    let connection = acquire().await?;
    guard().await?;
    let result = execute(connection).await;
    let checked = guard().await;
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            checked?;
            Ok(value)
        }
    }
}

/// One raw authenticated exec attempt. A failed stream can follow a
/// successful command, so retrying this mutation would be unsafe.
async fn exec_once<G, GF>(
    client: &OpenShellClient,
    sandbox: &str,
    workspace: &str,
    command: Vec<String>,
    stdin: Vec<u8>,
    guard: &G,
) -> Result<ExecResult, String>
where
    G: Fn() -> GF,
    GF: Future<Output = Result<(), String>>,
{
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
    guarded_command(
        guard,
        || async {
            client
                .raw_grpc_fresh()
                .await
                .map_err(|_| "OpenShell daemon authentication unavailable".to_string())
        },
        |mut grpc| async move {
            let execution = async {
                let mut stream = grpc
                    .exec_sandbox(request)
                    .await
                    .map_err(|_| {
                        "OpenShell daemon command failed; outcome may be unknown".to_string()
                    })?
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
                    exit_code: exit_code
                        .ok_or("OpenShell daemon command returned no exit status")?,
                })
            };
            tokio::time::timeout(EXEC_TIMEOUT + Duration::from_secs(5), execution)
                .await
                .map_err(|_| {
                    "OpenShell daemon command timed out; outcome may be unknown".to_string()
                })?
        },
    )
    .await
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
    let guard = || async {
        check_approval_hash(&roe_path, &policy.approval_hash)?;
        verify_live_runtime(client, &name, workspace, &digest, &compiled).await?;
        Ok(())
    };
    start_managed_daemon_in_sandbox(
        client,
        workspace,
        &name,
        &policy.approved_roe,
        &policy.approval_hash,
        guard,
    )
    .await
}

/// The caller owns this exact sandbox identity and must supply a live admission
/// check. A failed pre-command check stops dispatch; a failed post-command
/// check may follow an executed command and must not trigger a replay.
pub async fn start_managed_daemon_in_sandbox<G, GF>(
    client: &OpenShellClient,
    workspace: &str,
    name: &str,
    approved_roe: &[u8],
    approval_hash: &str,
    guard: G,
) -> Result<(), String>
where
    G: Fn() -> GF,
    GF: Future<Output = Result<(), String>>,
{
    if workspace.is_empty() || name.is_empty() {
        return Err("OpenShell daemon sandbox identity is missing".into());
    }
    if format!("{:x}", Sha256::digest(approved_roe)) != approval_hash {
        return Err("Approved scope hash changed before daemon startup".into());
    }
    let wire = serde_json::to_vec(&json!({
        "roe_b64": STANDARD.encode(approved_roe),
        "roe_sha256": approval_hash,
    }))
    .map_err(|_| "Approved scope cannot be encoded".to_string())?;
    let started = exec_once(
        client,
        name,
        workspace,
        vec!["/usr/bin/python3".into(), "-I".into(), MANAGED_START.into()],
        wire,
        &guard,
    )
    .await?;
    if started.exit_code != 0 {
        return Err("OpenShell session daemon failed to start".into());
    }
    let (pid, start) = startup_identity(&started.stdout)?;
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    let health_wire = serde_json::to_vec(&json!({"path": "/healthz", "body": {}, "timeout": 3}))
        .map_err(|_| "OpenShell health request cannot be encoded".to_string())?;
    loop {
        let health = exec_once(
            client,
            name,
            workspace,
            vec![
                "/usr/bin/python3".into(),
                "-I".into(),
                MANAGED_BRIDGE.into(),
            ],
            health_wire.clone(),
            &guard,
        )
        .await?;
        if health.exit_code == 0 && ready_response(&health.stdout, pid, &start)? {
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
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn guard_brackets_single_command_and_prevents_refused_exec() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let checked = events.clone();
        let acquired = events.clone();
        let executed = events.clone();
        let result = guarded_command(
            &|| {
                let checked = checked.clone();
                async move {
                    checked.lock().unwrap().push("check");
                    Ok(())
                }
            },
            || async move {
                acquired.lock().unwrap().push("acquire");
                Ok(())
            },
            |()| async move {
                executed.lock().unwrap().push("exec");
                Ok(ExecResult {
                    stdout: vec![],
                    exit_code: 0,
                })
            },
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(
            *events.lock().unwrap(),
            ["acquire", "check", "exec", "check"]
        );

        let attempts = Arc::new(Mutex::new(0));
        let calls = attempts.clone();
        let result = guarded_command(
            &|| async { Err("revoked".into()) },
            || async { Ok(()) },
            |()| async move {
                *calls.lock().unwrap() += 1;
                Ok(ExecResult {
                    stdout: vec![],
                    exit_code: 0,
                })
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), "revoked");
        assert_eq!(*attempts.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn post_command_refusal_hides_success_without_replay() {
        let checks = Arc::new(Mutex::new(0));
        let seen = checks.clone();
        let result = guarded_command(
            &|| {
                let seen = seen.clone();
                async move {
                    let mut count = seen.lock().unwrap();
                    *count += 1;
                    if *count == 2 {
                        Err("revoked".into())
                    } else {
                        Ok(())
                    }
                }
            },
            || async { Ok(()) },
            |()| async {
                Ok(ExecResult {
                    stdout: vec![],
                    exit_code: 0,
                })
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), "revoked");
        assert_eq!(*checks.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn refusal_between_start_and_health_prevents_health_exec() {
        let checks = Arc::new(Mutex::new(0));
        let executions = Arc::new(Mutex::new(0));
        let guard = || {
            let checks = checks.clone();
            async move {
                let mut count = checks.lock().unwrap();
                *count += 1;
                if *count == 3 {
                    Err("window ended".into())
                } else {
                    Ok(())
                }
            }
        };
        for expected in [true, false] {
            let executions = executions.clone();
            let outcome = guarded_command(
                &guard,
                || async { Ok(()) },
                |()| async move {
                    *executions.lock().unwrap() += 1;
                    Ok(ExecResult {
                        stdout: vec![],
                        exit_code: 0,
                    })
                },
            )
            .await;
            assert_eq!(outcome.is_ok(), expected);
        }
        assert_eq!(*executions.lock().unwrap(), 1);
        assert_eq!(*checks.lock().unwrap(), 3);
    }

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
