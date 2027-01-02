//! Born-confined OpenShell sandbox provisioning for a local approved RoE.

use std::collections::HashMap;
use std::time::Duration;

use openshell_sdk::{OpenShellClient, raw};
use raw::proto::sandbox::v1::SandboxPolicy;
use raw::proto::{Sandbox, SandboxPhase, SandboxStatus};

use super::admission::{VerifiedRuntime, check_approval_hash, verify_live_runtime};
use super::policy::compiled_to_proto;
use super::reconcile::{Approved, LiveGateway, reconcile};
use super::roe::{WorkspacePolicy, engagement_digest, sandbox_binding_digest, sandbox_name};

pub(super) const BINDING_LABEL: &str = "decepticon-binding";
pub(crate) const DEFAULT_IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox:latest";
pub(super) const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const READY_TIMEOUT: Duration = Duration::from_secs(120);
const READY_POLL: Duration = Duration::from_millis(500);

pub(super) fn create_request(
    name: &str,
    workspace: &str,
    binding_digest: &str,
    image: &str,
    policy: SandboxPolicy,
) -> Result<raw::CreateSandboxRequest, String> {
    if name.is_empty() || workspace.is_empty() || binding_digest.is_empty() || image.is_empty() {
        return Err("OpenShell sandbox creation requires a complete binding".into());
    }
    if policy.version == 0 {
        return Err("OpenShell sandbox creation requires a compiled policy".into());
    }
    Ok(raw::CreateSandboxRequest {
        workspace_scope: Some(raw::proto::workspace_selector(workspace)),
        name: name.into(),
        labels: HashMap::from([(BINDING_LABEL.into(), binding_digest.into())]),
        spec: Some(raw::ProtoSandboxSpec {
            template: Some(raw::SandboxTemplate {
                image: image.into(),
                ..Default::default()
            }),
            policy: Some(policy),
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub(crate) async fn get_sandbox(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
) -> Result<Option<Sandbox>, String> {
    let request = raw::GetSandboxRequest {
        name: name.into(),
        workspace_scope: Some(raw::proto::workspace_selector(workspace)),
    };
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .map_err(|_| "OpenShell sandbox lookup authentication unavailable".to_string())?;
    let observed = tokio::time::timeout(RPC_TIMEOUT, grpc.get_sandbox(request))
        .await
        .map_err(|_| "OpenShell sandbox lookup timed out".to_string())?;
    match observed {
        Ok(response) => response
            .into_inner()
            .sandbox
            .ok_or("OpenShell sandbox lookup returned no sandbox".into())
            .map(Some),
        Err(status) if status.code() == tonic::Code::NotFound => Ok(None),
        Err(status) => Err(format!("OpenShell sandbox lookup failed: {status}")),
    }
}

/// `Ready` can precede the supervisor's report of the loaded policy, and
/// admission needs that report.
fn started(status: &SandboxStatus) -> bool {
    status.phase == SandboxPhase::Ready as i32 && status.current_policy_version != 0
}

async fn await_ready(client: &OpenShellClient, name: &str, workspace: &str) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        let sandbox = get_sandbox(client, name, workspace)
            .await?
            .ok_or("OpenShell sandbox disappeared during provisioning")?;
        let status = sandbox.status.unwrap_or_default();
        if started(&status) {
            return Ok(());
        }
        if matches!(
            SandboxPhase::try_from(status.phase),
            Ok(SandboxPhase::Error
                | SandboxPhase::Deleting
                | SandboxPhase::Stopped
                | SandboxPhase::Completed)
        ) {
            return Err("OpenShell sandbox failed to become ready".into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("OpenShell sandbox did not become ready before timeout".into());
        }
        tokio::time::sleep(READY_POLL).await;
    }
}

fn image_or_default(image: Option<&str>) -> &str {
    image
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_IMAGE)
}

/// Create the sandbox and wait for it to become ready.
pub(super) async fn create_and_await_ready(
    client: &OpenShellClient,
    workspace: &str,
    request: raw::CreateSandboxRequest,
) -> Result<(), String> {
    let name = request.name.clone();
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .map_err(|_| "OpenShell sandbox creation authentication unavailable".to_string())?;
    tokio::time::timeout(RPC_TIMEOUT, grpc.create_sandbox(request))
        .await
        .map_err(|_| "OpenShell sandbox creation timed out; outcome may be unknown".to_string())?
        .map_err(|status| format!("OpenShell sandbox creation failed: {status}"))?;
    await_ready(client, &name, workspace).await
}

/// Put the approved RoE on the engagement's one sandbox, then verify it.
pub async fn ensure_policy_sandbox(
    client: &OpenShellClient,
    workspace: &str,
    policy: &WorkspacePolicy,
    image: Option<&str>,
) -> Result<(String, VerifiedRuntime), String> {
    let local_path = policy
        .workspace
        .to_str()
        .ok_or("OpenShell workspace path is not UTF-8")?;
    let name = sandbox_name(
        local_path,
        &policy.compiled.canonical_hash,
        &policy.approval_hash,
    )?;
    let engagement = engagement_digest(local_path)?;
    let digest = sandbox_binding_digest(
        local_path,
        &policy.compiled.canonical_hash,
        &policy.approval_hash,
    )?;
    let compiled = compiled_to_proto(&policy.compiled)?;
    let roe_path = policy.workspace.join("plan/roe.json");
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    let record = policy.workspace.join(format!(".openshell-sandbox.{name}"));
    let approved = Approved {
        workspace,
        name: &name,
        engagement: &engagement,
        binding: &digest,
        approval: &policy.approval_hash,
        image: image_or_default(image),
        policy: &compiled,
        record: &record,
    };
    reconcile(&LiveGateway { client, workspace }, &approved).await?;
    let verified = verify_live_runtime(client, &name, workspace, &digest, &compiled).await?;
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    Ok((name, verified))
}

/// Create a policy-bound sandbox from birth, or verify an existing one. A
/// mismatched name never triggers an in-place policy update. The caller
/// supplies its policy and any required approval binding.
pub(crate) async fn ensure_bound_sandbox(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    image: Option<&str>,
    compiled: &SandboxPolicy,
) -> Result<VerifiedRuntime, String> {
    if get_sandbox(client, name, workspace).await?.is_none() {
        let request = create_request(
            name,
            workspace,
            binding_digest,
            image_or_default(image),
            compiled.clone(),
        )?;
        create_and_await_ready(client, workspace, request).await?;
    }
    verify_live_runtime(client, name, workspace, binding_digest, compiled).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_sandbox_without_a_loaded_policy_has_not_started() {
        let mut status = SandboxStatus {
            phase: SandboxPhase::Ready as i32,
            ..Default::default()
        };
        assert!(!started(&status));
        status.current_policy_version = 2;
        assert!(started(&status));
        status.phase = SandboxPhase::Provisioning as i32;
        assert!(!started(&status));
    }

    #[test]
    fn create_request_has_policy_and_full_binding_from_birth() {
        let policy = SandboxPolicy {
            version: 1,
            ..Default::default()
        };
        let request = create_request(
            "dcpt-123",
            "default",
            "complete-binding-digest",
            "registry.example/decepticon:tag",
            policy.clone(),
        )
        .expect("policy-bearing request");
        assert_eq!(request.name, "dcpt-123");
        assert_eq!(request.labels[BINDING_LABEL], "complete-binding-digest");
        assert!(matches!(
            request.workspace_scope.unwrap().selection,
            Some(raw::proto::datamodel::v1::workspace_selector::Selection::Workspace(name))
                if name == "default"
        ));
        let spec = request.spec.expect("initial spec");
        assert_eq!(
            spec.template.expect("image").image,
            "registry.example/decepticon:tag"
        );
        assert_eq!(spec.policy, Some(policy));
        assert!(
            create_request(
                "",
                "default",
                "digest",
                "image",
                SandboxPolicy {
                    version: 1,
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            create_request(
                "name",
                "default",
                "digest",
                "image",
                SandboxPolicy::default()
            )
            .is_err()
        );
    }
}
