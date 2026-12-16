//! Born-confined OpenShell sandbox provisioning for a local approved RoE.

use std::collections::HashMap;
use std::time::Duration;

use openshell_sdk::{OpenShellClient, raw};
use raw::proto::sandbox::v1::SandboxPolicy;
use raw::proto::{Sandbox, SandboxPhase};

use super::admission::{VerifiedRuntime, check_approval_hash, verify_live_runtime};
use super::policy::compiled_to_proto;
use super::roe::{WorkspacePolicy, sandbox_binding_digest, sandbox_name, work_owner_digest};

const BINDING_LABEL: &str = "decepticon-binding";
pub(crate) const WORK_LABEL: &str = "decepticon-work";
pub(crate) const KIND_LABEL: &str = "decepticon-kind";
pub(crate) const ENGAGEMENT_KIND: &str = "engagement";
const DEFAULT_IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox:latest";
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const READY_TIMEOUT: Duration = Duration::from_secs(120);
const READY_POLL: Duration = Duration::from_millis(500);

fn create_request(
    name: &str,
    workspace: &str,
    binding_digest: &str,
    owner: Option<&str>,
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
        labels: {
            let mut labels = HashMap::from([(BINDING_LABEL.into(), binding_digest.into())]);
            if let Some(owner) = owner {
                labels.insert(WORK_LABEL.into(), owner.into());
                labels.insert(KIND_LABEL.into(), ENGAGEMENT_KIND.into());
            }
            labels
        },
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

async fn await_ready(client: &OpenShellClient, name: &str, workspace: &str) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        let sandbox = get_sandbox(client, name, workspace)
            .await?
            .ok_or("OpenShell sandbox disappeared during provisioning")?;
        let phase = sandbox
            .status
            .as_ref()
            .map(|status| status.phase)
            .unwrap_or_default();
        if phase == SandboxPhase::Ready as i32 {
            return Ok(());
        }
        if matches!(
            SandboxPhase::try_from(phase),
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

/// Create with the compiled policy in the initial RPC, or verify an existing
/// exact binding. A mismatched name never triggers an in-place policy update.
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
    let digest = sandbox_binding_digest(
        local_path,
        &policy.compiled.canonical_hash,
        &policy.approval_hash,
    )?;
    let owner = work_owner_digest(local_path)?;
    let compiled = compiled_to_proto(&policy.compiled)?;
    let roe_path = policy.workspace.join("plan/roe.json");
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    let verified = ensure_bound_sandbox(
        client,
        &name,
        workspace,
        &digest,
        Some(&owner),
        image,
        &compiled,
    )
    .await?;
    check_approval_hash(&roe_path, &policy.approval_hash)?;
    Ok((name, verified))
}

/// Create a policy-bound sandbox from birth, or verify an existing one.
/// The caller supplies its policy and any required approval binding.
pub(crate) async fn ensure_bound_sandbox(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    owner: Option<&str>,
    image: Option<&str>,
    compiled: &SandboxPolicy,
) -> Result<VerifiedRuntime, String> {
    let existing = get_sandbox(client, name, workspace).await?;
    if let Some(existing) = &existing {
        if let Some(owner) = owner {
            let labels = &existing
                .metadata
                .as_ref()
                .ok_or("OpenShell sandbox has no metadata")?
                .labels;
            if labels.get(WORK_LABEL).map(String::as_str) != Some(owner)
                || labels.get(KIND_LABEL).map(String::as_str) != Some(ENGAGEMENT_KIND)
                || labels.get(BINDING_LABEL).map(String::as_str) != Some(binding_digest)
            {
                return Err("OpenShell sandbox ownership does not match the work".into());
            }
        }
    }
    if existing.is_none() {
        let request = create_request(
            name,
            workspace,
            binding_digest,
            owner,
            image
                .filter(|value| !value.is_empty())
                .unwrap_or(DEFAULT_IMAGE),
            compiled.clone(),
        )?;
        let mut grpc = client
            .raw_grpc_fresh()
            .await
            .map_err(|_| "OpenShell sandbox creation authentication unavailable".to_string())?;
        tokio::time::timeout(RPC_TIMEOUT, grpc.create_sandbox(request))
            .await
            .map_err(|_| {
                "OpenShell sandbox creation timed out; outcome may be unknown".to_string()
            })?
            .map_err(|status| format!("OpenShell sandbox creation failed: {status}"))?;
        await_ready(client, name, workspace).await?;
    }
    verify_live_runtime(client, name, workspace, binding_digest, compiled).await
}

#[cfg(test)]
mod tests {
    use super::*;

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
            Some("opaque-owner"),
            "registry.example/decepticon:tag",
            policy.clone(),
        )
        .expect("policy-bearing request");
        assert_eq!(request.name, "dcpt-123");
        assert_eq!(request.labels[BINDING_LABEL], "complete-binding-digest");
        assert_eq!(request.labels[WORK_LABEL], "opaque-owner");
        assert_eq!(request.labels[KIND_LABEL], ENGAGEMENT_KIND);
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
                None,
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
                None,
                "image",
                SandboxPolicy::default()
            )
            .is_err()
        );
    }
}
