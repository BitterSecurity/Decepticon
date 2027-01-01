//! Read-only verification of a live OpenShell sandbox before execution.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openshell_sdk::{OpenShellClient, raw};
use raw::proto::sandbox::v1::{GetSandboxConfigRequest, GetSandboxConfigResponse, SandboxPolicy};
use raw::proto::{
    GetGatewayInfoRequest, GetGatewayInfoResponse, GetSandboxPolicyStatusRequest,
    GetSandboxPolicyStatusResponse, GetSandboxRequest, PolicyStatus, Sandbox, SandboxPhase,
};
use sha2::{Digest, Sha256};

use super::policy::{compiled_to_proto, effective_policy_matches};
use super::provision::BINDING_LABEL;
use super::reconcile::ENGAGEMENT_LABEL;
use super::roe::{WorkspacePolicy, sandbox_binding_digest, sandbox_name};
use super::transport::{AdmissionReader, OpenShellAdmission, OpenShellTransport};
use crate::trusted_state;

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const ADMISSION_TTL: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdentityEvidence {
    Reported,
    ContainerPolicy,
}

#[derive(Clone, Copy)]
struct IdentityContext<'a> {
    workspace: &'a str,
    binding_digest: &'a str,
    compiled_policy: &'a SandboxPolicy,
    evidence: IdentityEvidence,
    exact: Option<ExactRuntimeIdentity<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ExactRuntimeIdentity<'a> {
    pub sandbox_name: &'a str,
    pub sandbox_id: &'a str,
    pub labels: &'a HashMap<String, String>,
    pub image: &'a str,
}

/// The OpenShell 0.1.15 Docker and Podman drivers apply the policy's numeric
/// UID:GID but do not report a resolved workload identity, so the gateway
/// omits the `WorkloadIdentity` condition. Only this exact gateway release and
/// driver build may fall back to the requested policy identity. The driver
/// version embeds the OpenShell commit it was built from
/// (containers/openshell-gateway.Dockerfile).
const CONTAINER_POLICY_GATEWAY_VERSION: &str = "0.1.15";
const CONTAINER_POLICY_DRIVER_VERSION: &str = "0.0.1-dev.2458+g8805a42d9";
const CONTAINER_POLICY_DRIVERS: [&str; 2] = ["docker", "podman"];

fn identity_evidence(info: &GetGatewayInfoResponse) -> IdentityEvidence {
    if info.gateway_version == CONTAINER_POLICY_GATEWAY_VERSION
        && info.compute_drivers.len() == 1
        && CONTAINER_POLICY_DRIVERS.contains(&info.compute_drivers[0].name.as_str())
        && info.compute_drivers[0]
            .capabilities
            .as_ref()
            .is_some_and(|capabilities| {
                capabilities.driver_name == info.compute_drivers[0].name
                    && capabilities.driver_version == CONTAINER_POLICY_DRIVER_VERSION
            })
    {
        IdentityEvidence::ContainerPolicy
    } else {
        IdentityEvidence::Reported
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRuntime {
    pub sandbox_id: String,
    pub runtime_generation: String,
    pub policy_version: u32,
    pub policy_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveRuntimeError {
    GatewayUnavailable,
    NotReady,
    ObservationMismatch(String),
}

impl LiveRuntimeError {
    pub(crate) fn from_status(_status: tonic::Status) -> Self {
        Self::GatewayUnavailable
    }
}

impl std::fmt::Display for LiveRuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GatewayUnavailable => {
                formatter.write_str("OpenShell policy observation unavailable")
            }
            Self::NotReady => formatter.write_str("OpenShell sandbox is not ready"),
            Self::ObservationMismatch(message) => formatter.write_str(message),
        }
    }
}

fn generation(status: &raw::proto::SandboxStatus) -> Result<String, String> {
    let started_ms = status
        .main_process_started_time
        .as_ref()
        .map_or(0_i64, |stamp| {
            stamp.seconds.saturating_mul(1000) + i64::from(stamp.nanos / 1_000_000)
        });
    if status.current_policy_version == 0 {
        return Err("OpenShell sandbox has no loaded policy version".into());
    }
    Ok(format!(
        "{}:{started_ms}:{}",
        status.current_policy_version, status.restart_count
    ))
}

pub(crate) fn sandbox_phase_is_successful(phase: i32) -> bool {
    matches!(
        SandboxPhase::try_from(phase),
        Ok(SandboxPhase::Ready | SandboxPhase::Completed)
    )
}

fn identity(
    sandbox: &Sandbox,
    context: &IdentityContext<'_>,
) -> Result<(String, String, u32), String> {
    let metadata = sandbox
        .metadata
        .as_ref()
        .ok_or("OpenShell sandbox has no metadata")?;
    let status = sandbox
        .status
        .as_ref()
        .ok_or("OpenShell sandbox has no status")?;
    if !sandbox_phase_is_successful(status.phase) {
        return Err("OpenShell sandbox is not ready".into());
    }
    if metadata.workspace != context.workspace {
        return Err("OpenShell sandbox belongs to a different workspace".into());
    }
    // An engagement's sandbox outlives each approval, so its binding is an
    // annotation that the gateway rewrites with each approved policy revision.
    let bindings = if metadata.labels.contains_key(ENGAGEMENT_LABEL) {
        &metadata.annotations
    } else {
        &metadata.labels
    };
    if metadata.id.is_empty()
        || context.binding_digest.is_empty()
        || bindings.get(BINDING_LABEL).map(String::as_str) != Some(context.binding_digest)
    {
        return Err("OpenShell binding does not match owned workspace and policy".into());
    }
    if let Some(expected) = &context.exact {
        let image = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.template.as_ref())
            .map(|template| template.image.as_str());
        if metadata.name != expected.sandbox_name
            || metadata.id != expected.sandbox_id
            || !expected
                .labels
                .iter()
                .all(|(key, value)| metadata.labels.get(key) == Some(value))
            || image != Some(expected.image)
        {
            return Err("OpenShell sandbox identity changed during verification".into());
        }
    }
    Ok((
        metadata.id.clone(),
        generation(status)?,
        status.current_policy_version,
    ))
}

fn verify_workload_identity(
    sandbox: &Sandbox,
    policy: &SandboxPolicy,
    evidence: IdentityEvidence,
) -> Result<(), String> {
    let process = policy
        .process
        .as_ref()
        .ok_or("OpenShell workload policy has no process identity")?;
    for selector in [&process.run_as_user, &process.run_as_group] {
        if selector
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
            .is_none()
        {
            return Err("OpenShell workload policy must select a nonroot numeric identity".into());
        }
    }
    let expected = format!(
        "Resolved workload UID:GID is {}:{}",
        process.run_as_user, process.run_as_group
    );
    let status = sandbox
        .status
        .as_ref()
        .ok_or("OpenShell sandbox has no status")?;
    let mut conditions = status
        .conditions
        .iter()
        .filter(|condition| condition.r#type == "WorkloadIdentity");
    let Some(condition) = conditions.next() else {
        if evidence != IdentityEvidence::ContainerPolicy {
            return Err("OpenShell workload identity was not reported".into());
        }
        let requested = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.policy.as_ref())
            .and_then(|policy| policy.process.as_ref())
            .ok_or("OpenShell container sandbox has no requested process identity")?;
        if requested != process {
            return Err(
                "OpenShell container sandbox process identity differs from compiled policy".into(),
            );
        }
        return Ok(());
    };
    if conditions.next().is_some()
        || condition.status != "True"
        || condition.reason != "DriverResolved"
        || condition.message != expected
    {
        return Err("OpenShell workload identity does not match compiled policy".into());
    }
    Ok(())
}

/// Verify gateway observations on both sides of policy/ACK reads. This is an
/// observation; the transport still rechecks a trusted current admission on
/// every operation.
pub fn verify_runtime_snapshot(
    before: &Sandbox,
    config: &GetSandboxConfigResponse,
    policy_status: &GetSandboxPolicyStatusResponse,
    after: &Sandbox,
    workspace: &str,
    binding_digest: &str,
    compiled_policy: &SandboxPolicy,
) -> Result<VerifiedRuntime, String> {
    verify_runtime_snapshot_with_evidence(
        before,
        config,
        policy_status,
        after,
        IdentityContext {
            workspace,
            binding_digest,
            compiled_policy,
            evidence: IdentityEvidence::Reported,
            exact: None,
        },
    )
}

fn verify_runtime_snapshot_with_evidence(
    before: &Sandbox,
    config: &GetSandboxConfigResponse,
    policy_status: &GetSandboxPolicyStatusResponse,
    after: &Sandbox,
    context: IdentityContext<'_>,
) -> Result<VerifiedRuntime, String> {
    let compiled_policy = context.compiled_policy;
    let evidence = context.evidence;
    let (sandbox_id, runtime_generation, before_version) = identity(before, &context)?;
    verify_workload_identity(before, compiled_policy, evidence)?;
    if config.version == 0 {
        return Err("OpenShell sandbox config has no admitted policy".into());
    }
    let effective = config
        .policy
        .as_ref()
        .ok_or("OpenShell sandbox config has no policy")?;
    effective_policy_matches(effective, compiled_policy)?;
    let revision = policy_status
        .revision
        .as_ref()
        .ok_or("OpenShell policy has no loaded revision")?;
    if revision.status != PolicyStatus::Loaded as i32
        || revision.version != config.version
        || policy_status.active_version != config.version
        || config.policy_hash.is_empty()
        || revision.policy_hash != config.policy_hash
        || revision.policy.as_ref() != Some(effective)
    {
        return Err("OpenShell effective policy has no matching loaded acknowledgement".into());
    }
    let (after_id, after_generation, after_version) = identity(after, &context)?;
    verify_workload_identity(after, compiled_policy, evidence)?;
    if after_id != sandbox_id
        || after_version != config.version
        || before_version != config.version
        || after_generation != runtime_generation
    {
        return Err("OpenShell runtime changed during policy verification".into());
    }
    Ok(VerifiedRuntime {
        sandbox_id,
        runtime_generation,
        policy_version: config.version,
        policy_hash: config.policy_hash.clone(),
    })
}

async fn bounded<T>(
    future: impl std::future::Future<Output = Result<T, tonic::Status>>,
) -> Result<T, LiveRuntimeError> {
    tokio::time::timeout(RPC_TIMEOUT, future)
        .await
        .map_err(|_| LiveRuntimeError::GatewayUnavailable)?
        .map_err(LiveRuntimeError::from_status)
}

/// Use the SDK's authenticated raw gRPC client because the curated SDK
/// surface does not expose effective-policy or loaded-ACK reads.
pub(crate) async fn verify_live_runtime_typed(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    compiled_policy: &SandboxPolicy,
) -> Result<VerifiedRuntime, LiveRuntimeError> {
    verify_live_runtime_typed_with_phase(
        client,
        name,
        workspace,
        binding_digest,
        compiled_policy,
        false,
        None,
    )
    .await
}

pub(crate) async fn verify_ready_runtime_typed(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    compiled_policy: &SandboxPolicy,
    exact: ExactRuntimeIdentity<'_>,
) -> Result<VerifiedRuntime, LiveRuntimeError> {
    verify_live_runtime_typed_with_phase(
        client,
        name,
        workspace,
        binding_digest,
        compiled_policy,
        true,
        Some(exact),
    )
    .await
}

async fn verify_live_runtime_typed_with_phase(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    compiled_policy: &SandboxPolicy,
    ready_only: bool,
    exact: Option<ExactRuntimeIdentity<'_>>,
) -> Result<VerifiedRuntime, LiveRuntimeError> {
    let context = IdentityContext {
        workspace,
        binding_digest,
        compiled_policy,
        evidence: IdentityEvidence::Reported,
        exact,
    };
    let selector = || Some(raw::proto::workspace_selector(workspace));
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .map_err(|_| LiveRuntimeError::GatewayUnavailable)?;
    let gateway_before = bounded(grpc.get_gateway_info(GetGatewayInfoRequest {}))
        .await?
        .into_inner();
    let evidence = identity_evidence(&gateway_before);
    let get = || GetSandboxRequest {
        workspace_scope: selector(),
        name: name.into(),
    };
    let before = bounded(grpc.get_sandbox(get()))
        .await?
        .into_inner()
        .sandbox
        .ok_or(LiveRuntimeError::NotReady)?;
    if !runtime_phase_allowed(&before, ready_only) {
        return Err(LiveRuntimeError::NotReady);
    }
    identity(&before, &context).map_err(LiveRuntimeError::ObservationMismatch)?;
    let config = bounded(grpc.get_sandbox_config(GetSandboxConfigRequest {
        workspace_scope: selector(),
        name: name.into(),
        supported_capabilities: Vec::new(),
    }))
    .await?
    .into_inner();
    if config.version == 0 {
        return Err(LiveRuntimeError::ObservationMismatch(
            "OpenShell sandbox config has no admitted policy".into(),
        ));
    }
    effective_policy_matches(
        config.policy.as_ref().ok_or_else(|| {
            LiveRuntimeError::ObservationMismatch("OpenShell sandbox config has no policy".into())
        })?,
        compiled_policy,
    )
    .map_err(LiveRuntimeError::ObservationMismatch)?;
    let policy_status = bounded(
        grpc.get_sandbox_policy_status(GetSandboxPolicyStatusRequest {
            workspace_scope: selector(),
            sandbox: name.into(),
            version: config.version,
            ..Default::default()
        }),
    )
    .await?
    .into_inner();
    let after = bounded(grpc.get_sandbox(get()))
        .await?
        .into_inner()
        .sandbox
        .ok_or(LiveRuntimeError::NotReady)?;
    if !runtime_phase_allowed(&after, ready_only) {
        return Err(LiveRuntimeError::NotReady);
    }
    let gateway_after = bounded(grpc.get_gateway_info(GetGatewayInfoRequest {}))
        .await?
        .into_inner();
    if gateway_after != gateway_before {
        return Err(LiveRuntimeError::ObservationMismatch(
            "OpenShell gateway driver changed during policy verification".into(),
        ));
    }
    verify_runtime_snapshot_with_evidence(
        &before,
        &config,
        &policy_status,
        &after,
        IdentityContext {
            workspace,
            binding_digest,
            compiled_policy,
            evidence,
            exact: context.exact,
        },
    )
    .map_err(LiveRuntimeError::ObservationMismatch)
}

fn runtime_phase_allowed(sandbox: &Sandbox, ready_only: bool) -> bool {
    sandbox.status.as_ref().is_some_and(|status| {
        if ready_only {
            status.phase == SandboxPhase::Ready as i32
        } else {
            sandbox_phase_is_successful(status.phase)
        }
    })
}

pub async fn verify_live_runtime(
    client: &OpenShellClient,
    name: &str,
    workspace: &str,
    binding_digest: &str,
    compiled_policy: &SandboxPolicy,
) -> Result<VerifiedRuntime, String> {
    verify_live_runtime_typed(client, name, workspace, binding_digest, compiled_policy)
        .await
        .map_err(|error| error.to_string())
}

/// Operator-owned admission state. Construct this only after the managed
/// session daemon has passed readiness, then hand its readers to the transport.
pub struct LocalAdmissionSource {
    client: OpenShellClient,
    name: String,
    workspace: String,
    roe_path: PathBuf,
    binding_digest: String,
    binding_id: String,
    approval_hash: String,
    compiled_hash: String,
    compiled_policy: SandboxPolicy,
    receipt: tokio::sync::Mutex<OpenShellAdmission>,
}

fn checked_expiry() -> Result<f64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "OpenShell clock unavailable".to_string())?
        .as_secs_f64()
        + ADMISSION_TTL.as_secs_f64())
}

pub(crate) fn check_approval_hash(path: &Path, expected: &str) -> Result<(), String> {
    if path.file_name().and_then(|part| part.to_str()) != Some("roe.json")
        || path
            .parent()
            .and_then(Path::file_name)
            .and_then(|part| part.to_str())
            != Some("plan")
    {
        return Err("OpenShell approved RoE path is invalid".into());
    }
    let workspace = path
        .parent()
        .and_then(Path::parent)
        .ok_or("OpenShell approved RoE path is invalid")?;
    let approved = trusted_state::roe_bytes(workspace).map_err(|_| {
        "OpenShell approved RoE is unavailable or differs from trusted state".to_string()
    })?;
    if format!("{:x}", Sha256::digest(approved)) != expected {
        return Err("OpenShell approved RoE changed".into());
    }
    Ok(())
}

impl LocalAdmissionSource {
    /// Attach to a sandbox that was provisioned with this exact compiled
    /// policy. The constructor makes no network or policy mutation.
    pub async fn attach(
        client: OpenShellClient,
        workspace: String,
        policy: WorkspacePolicy,
        binding_id: Option<String>,
    ) -> Result<Arc<Self>, String> {
        let path = policy
            .workspace
            .to_str()
            .ok_or("OpenShell workspace path is not UTF-8")?;
        let name = sandbox_name(path, &policy.compiled.canonical_hash, &policy.approval_hash)?;
        let binding_digest =
            sandbox_binding_digest(path, &policy.compiled.canonical_hash, &policy.approval_hash)?;
        let compiled_policy = compiled_to_proto(&policy.compiled)?;
        let roe_path = policy.workspace.join("plan/roe.json");
        check_approval_hash(&roe_path, &policy.approval_hash)?;
        let runtime = verify_live_runtime(
            &client,
            &name,
            &workspace,
            &binding_digest,
            &compiled_policy,
        )
        .await?;
        check_approval_hash(&roe_path, &policy.approval_hash)?;
        let binding_id = binding_id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("local-{name}"));
        let receipt = OpenShellAdmission {
            binding_id: binding_id.clone(),
            sandbox_id: runtime.sandbox_id,
            workspace: workspace.clone(),
            runtime_generation: runtime.runtime_generation,
            approval_hash: policy.approval_hash.clone(),
            effective_policy_hash: policy.compiled.canonical_hash.clone(),
            expires_at: checked_expiry()?,
            ready: true,
        };
        Ok(Arc::new(Self {
            client,
            name,
            workspace,
            roe_path,
            binding_digest,
            binding_id,
            approval_hash: policy.approval_hash,
            compiled_hash: policy.compiled.canonical_hash,
            compiled_policy,
            receipt: tokio::sync::Mutex::new(receipt),
        }))
    }

    pub fn sandbox_name(&self) -> &str {
        &self.name
    }

    pub async fn initial_receipt(&self) -> OpenShellAdmission {
        self.receipt.lock().await.clone()
    }

    /// Recheck the approved bytes and gateway identity for a cached binding.
    /// Receipt expiration is renewed by the transport before an operation.
    pub async fn verify_current(&self) -> Result<(), String> {
        let held = self.receipt.lock().await;
        let live = self.verified_runtime().await?;
        if live.sandbox_id != held.sandbox_id || live.runtime_generation != held.runtime_generation
        {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        Ok(())
    }

    /// Construct the session transport after the managed daemon passes
    /// readiness. The transport verifies this source before it can run.
    pub async fn transport(self: &Arc<Self>) -> Result<Arc<OpenShellTransport>, String> {
        let transport = OpenShellTransport::new(
            self.client.clone(),
            self.name.clone(),
            self.initial_receipt().await,
            self.current_reader(),
            Some(self.renew_reader()),
        )
        .await?;
        Ok(Arc::new(transport))
    }

    async fn verified_runtime(&self) -> Result<VerifiedRuntime, String> {
        check_approval_hash(&self.roe_path, &self.approval_hash)?;
        let runtime = verify_live_runtime(
            &self.client,
            &self.name,
            &self.workspace,
            &self.binding_digest,
            &self.compiled_policy,
        )
        .await?;
        check_approval_hash(&self.roe_path, &self.approval_hash)?;
        Ok(runtime)
    }

    async fn current(&self) -> Result<OpenShellAdmission, String> {
        let held = self.receipt.lock().await;
        let live = self.verified_runtime().await?;
        if live.sandbox_id == held.sandbox_id && live.runtime_generation == held.runtime_generation
        {
            return Ok(held.clone());
        }
        let mut changed = held.clone();
        changed.sandbox_id = live.sandbox_id;
        changed.runtime_generation = live.runtime_generation;
        Ok(changed)
    }

    async fn renew(&self) -> Result<OpenShellAdmission, String> {
        let mut held = self.receipt.lock().await;
        let live = self.verified_runtime().await?;
        if live.sandbox_id != held.sandbox_id
            || live.runtime_generation != held.runtime_generation
            || held.binding_id != self.binding_id
            || held.effective_policy_hash != self.compiled_hash
        {
            return Err("OpenShell execution admission changed or was revoked".into());
        }
        held.expires_at = checked_expiry()?;
        Ok(held.clone())
    }

    pub fn current_reader(self: &Arc<Self>) -> AdmissionReader {
        let source = self.clone();
        Arc::new(move || {
            let source = source.clone();
            Box::pin(async move { source.current().await })
        })
    }

    pub fn renew_reader(self: &Arc<Self>) -> AdmissionReader {
        let source = self.clone();
        Arc::new(move || {
            let source = source.clone();
            Box::pin(async move { source.renew().await })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openshell_sdk::raw::proto::{
        ComputeDriverCapabilities, ComputeDriverInfo, FilesystemPolicy, ObjectMeta, ProcessPolicy,
        SandboxCondition, SandboxPolicyRevision, SandboxSpec, SandboxStatus, SandboxTemplate,
    };
    use prost_types::Timestamp;
    use std::collections::HashMap;

    #[test]
    fn approved_roe_hash_is_checked_against_current_bytes() {
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::create_dir(workspace.path().join("plan")).unwrap();
        let path = workspace.path().join("plan/roe.json");
        std::fs::write(&path, b"approved").expect("approved RoE");
        let hash = format!("{:x}", Sha256::digest(b"approved"));
        check_approval_hash(&path, &hash).expect("original approval");
        std::fs::write(&path, b"changed").expect("changed RoE");
        assert!(check_approval_hash(&path, &hash).is_err());
        std::fs::remove_file(&path).expect("removed RoE");
        assert!(check_approval_hash(&path, &hash).is_err());
    }

    #[test]
    fn work_attachment_rejects_ready_to_completed_transition() {
        let (mut before, _, _, _) = fixture();
        let mut after = before.clone();
        before.status.as_mut().unwrap().phase = SandboxPhase::Ready as i32;
        after.status.as_mut().unwrap().phase = SandboxPhase::Completed as i32;
        assert!(runtime_phase_allowed(&before, true));
        assert!(!runtime_phase_allowed(&after, true));
        assert!(runtime_phase_allowed(&after, false));
    }

    fn fixture() -> (
        Sandbox,
        GetSandboxConfigResponse,
        GetSandboxPolicyStatusResponse,
        SandboxPolicy,
    ) {
        let compiled = SandboxPolicy {
            version: 1,
            filesystem: Some(FilesystemPolicy {
                include_workdir: true,
                ..Default::default()
            }),
            process: Some(ProcessPolicy {
                run_as_user: "1000".into(),
                run_as_group: "1000".into(),
            }),
            ..Default::default()
        };
        let before = Sandbox {
            metadata: Some(ObjectMeta {
                id: "sandbox-id".into(),
                name: "sandbox-name".into(),
                workspace: "default".into(),
                labels: HashMap::from([
                    (BINDING_LABEL.into(), "full-binding".into()),
                    ("decepticon-work-id".into(), "work-id".into()),
                    ("decepticon-intent-id".into(), "intent-id".into()),
                    ("decepticon-owner-nonce".into(), "owner".into()),
                ]),
                ..Default::default()
            }),
            status: Some(SandboxStatus {
                phase: SandboxPhase::Ready as i32,
                conditions: vec![SandboxCondition {
                    r#type: "WorkloadIdentity".into(),
                    status: "True".into(),
                    reason: "DriverResolved".into(),
                    message: "Resolved workload UID:GID is 1000:1000".into(),
                    ..Default::default()
                }],
                current_policy_version: 1,
                main_process_started_time: Some(Timestamp {
                    seconds: 5,
                    nanos: 200_000_000,
                }),
                restart_count: 2,
                ..Default::default()
            }),
            spec: Some(SandboxSpec {
                template: Some(SandboxTemplate {
                    image: "image@sha256:digest".into(),
                    ..Default::default()
                }),
                policy: Some(compiled.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let config = GetSandboxConfigResponse {
            version: 1,
            policy: Some(compiled.clone()),
            policy_hash: "effective-hash".into(),
            ..Default::default()
        };
        let status = GetSandboxPolicyStatusResponse {
            active_version: 1,
            revision: Some(SandboxPolicyRevision {
                status: PolicyStatus::Loaded as i32,
                version: 1,
                policy_hash: "effective-hash".into(),
                policy: Some(compiled.clone()),
                ..Default::default()
            }),
        };
        (before, config, status, compiled)
    }

    #[test]
    fn matching_loaded_policy_yields_stable_runtime_generation() {
        let (before, config, status, policy) = fixture();
        let result = verify_runtime_snapshot(
            &before,
            &config,
            &status,
            &before,
            "default",
            "full-binding",
            &policy,
        )
        .expect("verified");
        assert_eq!(result.sandbox_id, "sandbox-id");
        assert_eq!(result.runtime_generation, "1:5200:2");
    }

    #[test]
    fn exact_runtime_identity_rejects_drift_in_either_detailed_snapshot() {
        let (before, config, status, policy) = fixture();
        let labels = before.metadata.as_ref().unwrap().labels.clone();
        let exact = ExactRuntimeIdentity {
            sandbox_name: "sandbox-name",
            sandbox_id: "sandbox-id",
            labels: &labels,
            image: "image@sha256:digest",
        };
        let context = IdentityContext {
            workspace: "default",
            binding_digest: "full-binding",
            compiled_policy: &policy,
            evidence: IdentityEvidence::Reported,
            exact: Some(exact),
        };
        let mut drifted = Vec::new();

        let mut name = before.clone();
        name.metadata.as_mut().unwrap().name = "other-name".into();
        drifted.push(name);
        let mut id = before.clone();
        id.metadata.as_mut().unwrap().id = "other-id".into();
        drifted.push(id);
        let mut workspace = before.clone();
        workspace.metadata.as_mut().unwrap().workspace = "other-workspace".into();
        drifted.push(workspace);
        for label in [
            BINDING_LABEL,
            "decepticon-work-id",
            "decepticon-intent-id",
            "decepticon-owner-nonce",
        ] {
            let mut changed = before.clone();
            changed
                .metadata
                .as_mut()
                .unwrap()
                .labels
                .insert(label.into(), "changed".into());
            drifted.push(changed);
        }
        let mut image = before.clone();
        image
            .spec
            .as_mut()
            .unwrap()
            .template
            .as_mut()
            .unwrap()
            .image = "other@sha256:digest".into();
        drifted.push(image);

        for changed in drifted {
            assert!(
                verify_runtime_snapshot_with_evidence(&changed, &config, &status, &before, context)
                    .is_err()
            );
            assert!(
                verify_runtime_snapshot_with_evidence(&before, &config, &status, &changed, context)
                    .is_err()
            );
        }
    }

    #[test]
    fn completed_runtime_is_a_successful_admission_snapshot() {
        let (mut completed, config, status, policy) = fixture();
        completed.status.as_mut().expect("status").phase = SandboxPhase::Completed as i32;

        verify_runtime_snapshot(
            &completed,
            &config,
            &status,
            &completed,
            "default",
            "full-binding",
            &policy,
        )
        .expect("completed OpenShell runtime is successful");
    }

    #[test]
    fn missing_ack_and_runtime_change_fail_closed() {
        let (before, config, mut status, policy) = fixture();
        status.revision.as_mut().expect("revision").status = PolicyStatus::Pending as i32;
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
        status.revision.as_mut().expect("revision").status = PolicyStatus::Loaded as i32;
        let mut after = before.clone();
        after.status.as_mut().expect("status").restart_count += 1;
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &after,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
    }

    #[test]
    fn foreign_binding_and_policy_change_fail_closed() {
        let (before, config, status, mut policy) = fixture();
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "other",
                "full-binding",
                &policy
            )
            .is_err()
        );
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "different",
                &policy
            )
            .is_err()
        );
        policy.version = 2;
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
    }

    #[test]
    fn an_engagement_sandbox_admits_only_the_annotated_binding() {
        let (mut sandbox, config, status, policy) = fixture();
        let metadata = sandbox.metadata.as_mut().unwrap();
        metadata
            .labels
            .insert(ENGAGEMENT_LABEL.into(), "engagement".into());
        let verify = |sandbox: &Sandbox, binding| {
            verify_runtime_snapshot(
                sandbox, &config, &status, sandbox, "default", binding, &policy,
            )
        };
        // The creation-time label admits nothing once an engagement owns it.
        assert!(verify(&sandbox, "full-binding").is_err());
        sandbox
            .metadata
            .as_mut()
            .unwrap()
            .annotations
            .insert(BINDING_LABEL.into(), "next-binding".into());
        verify(&sandbox, "next-binding").expect("approved revision");
        assert!(verify(&sandbox, "full-binding").is_err());
    }

    #[test]
    fn missing_or_root_workload_identity_fails_admission() {
        let (mut before, config, status, policy) = fixture();
        let mut missing_process = policy.clone();
        missing_process.process = None;
        assert!(
            verify_workload_identity(&before, &missing_process, IdentityEvidence::Reported)
                .is_err()
        );
        before.status.as_mut().unwrap().conditions.clear();
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
        before
            .status
            .as_mut()
            .unwrap()
            .conditions
            .push(SandboxCondition {
                r#type: "WorkloadIdentity".into(),
                status: "True".into(),
                reason: "DriverResolved".into(),
                message: "Resolved workload UID:GID is 0:0".into(),
                ..Default::default()
            });
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
    }

    #[test]
    fn stock_container_identity_uses_only_matching_gateway_policy_evidence() {
        let (mut before, config, status, policy) = fixture();
        before.status.as_mut().unwrap().conditions.clear();
        let gateway = GetGatewayInfoResponse {
            gateway_version: CONTAINER_POLICY_GATEWAY_VERSION.into(),
            compute_drivers: vec![ComputeDriverInfo {
                name: "docker".into(),
                capabilities: Some(ComputeDriverCapabilities {
                    driver_name: "docker".into(),
                    driver_version: CONTAINER_POLICY_DRIVER_VERSION.into(),
                    ..Default::default()
                }),
            }],
            ..Default::default()
        };
        let evidence = identity_evidence(&gateway);
        assert_eq!(evidence, IdentityEvidence::ContainerPolicy);
        let podman = GetGatewayInfoResponse {
            compute_drivers: vec![ComputeDriverInfo {
                name: "podman".into(),
                capabilities: Some(ComputeDriverCapabilities {
                    driver_name: "podman".into(),
                    driver_version: CONTAINER_POLICY_DRIVER_VERSION.into(),
                    ..Default::default()
                }),
            }],
            ..gateway.clone()
        };
        assert_eq!(
            identity_evidence(&podman),
            IdentityEvidence::ContainerPolicy
        );
        let context = IdentityContext {
            workspace: "default",
            binding_digest: "full-binding",
            compiled_policy: &policy,
            evidence,
            exact: None,
        };
        assert!(
            verify_runtime_snapshot(
                &before,
                &config,
                &status,
                &before,
                "default",
                "full-binding",
                &policy
            )
            .is_err()
        );
        assert!(
            verify_runtime_snapshot_with_evidence(&before, &config, &status, &before, context)
                .is_ok()
        );

        let mut changed = before.clone();
        changed
            .spec
            .as_mut()
            .unwrap()
            .policy
            .as_mut()
            .unwrap()
            .process
            .as_mut()
            .unwrap()
            .run_as_user = "0".into();
        assert!(
            verify_runtime_snapshot_with_evidence(&changed, &config, &status, &before, context)
                .is_err()
        );
        assert!(
            verify_runtime_snapshot_with_evidence(&before, &config, &status, &changed, context)
                .is_err()
        );
        changed.spec = None;
        assert!(
            verify_runtime_snapshot_with_evidence(&changed, &config, &status, &before, context)
                .is_err()
        );

        let mut mismatched_report = before.clone();
        mismatched_report
            .status
            .as_mut()
            .unwrap()
            .conditions
            .push(SandboxCondition {
                r#type: "WorkloadIdentity".into(),
                status: "True".into(),
                reason: "DriverResolved".into(),
                message: "Resolved workload UID:GID is 0:0".into(),
                ..Default::default()
            });
        assert!(
            verify_runtime_snapshot_with_evidence(
                &mismatched_report,
                &config,
                &status,
                &mismatched_report,
                context
            )
            .is_err()
        );

        for changed_gateway in [
            GetGatewayInfoResponse {
                gateway_version: "0.1.12".into(),
                ..gateway.clone()
            },
            GetGatewayInfoResponse {
                compute_drivers: vec![],
                ..gateway.clone()
            },
            GetGatewayInfoResponse {
                compute_drivers: vec![ComputeDriverInfo {
                    capabilities: Some(ComputeDriverCapabilities {
                        driver_name: "docker".into(),
                        driver_version: "0.1.12".into(),
                        ..Default::default()
                    }),
                    ..gateway.compute_drivers[0].clone()
                }],
                ..gateway.clone()
            },
            GetGatewayInfoResponse {
                compute_drivers: vec![ComputeDriverInfo {
                    name: "podman".into(),
                    ..gateway.compute_drivers[0].clone()
                }],
                ..gateway.clone()
            },
            GetGatewayInfoResponse {
                compute_drivers: vec![ComputeDriverInfo {
                    name: "vm".into(),
                    capabilities: Some(ComputeDriverCapabilities {
                        driver_name: "vm".into(),
                        driver_version: CONTAINER_POLICY_DRIVER_VERSION.into(),
                        ..Default::default()
                    }),
                }],
                ..gateway.clone()
            },
        ] {
            assert_eq!(
                identity_evidence(&changed_gateway),
                IdentityEvidence::Reported
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires an isolated live OpenShell 0.1.15 Docker or Podman gateway and bound sandbox"]
    async fn stock_docker_gateway_admits_loaded_nonroot_policy() {
        use crate::sandbox::gateway::client_config;

        let endpoint = std::env::var("DECEPTICON_OPENSHELL_LIVE_ENDPOINT")
            .expect("DECEPTICON_OPENSHELL_LIVE_ENDPOINT");
        let name = std::env::var("DECEPTICON_OPENSHELL_LIVE_SANDBOX")
            .expect("DECEPTICON_OPENSHELL_LIVE_SANDBOX");
        let binding = std::env::var("DECEPTICON_OPENSHELL_LIVE_BINDING")
            .expect("DECEPTICON_OPENSHELL_LIVE_BINDING");
        let client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
            .await
            .expect("live gateway");
        let mut grpc = client.raw_grpc_fresh().await.expect("authenticated RPC");
        let gateway = grpc
            .get_gateway_info(GetGatewayInfoRequest {})
            .await
            .expect("gateway info")
            .into_inner();
        assert_eq!(
            identity_evidence(&gateway),
            IdentityEvidence::ContainerPolicy
        );
        let sandbox = grpc
            .get_sandbox(GetSandboxRequest {
                workspace_scope: Some(raw::proto::workspace_selector("default")),
                name: name.clone(),
            })
            .await
            .expect("sandbox")
            .into_inner()
            .sandbox
            .expect("sandbox response");
        assert!(
            sandbox
                .status
                .as_ref()
                .expect("sandbox status")
                .conditions
                .iter()
                .all(|condition| condition.r#type != "WorkloadIdentity")
        );
        let requested = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.policy.as_ref())
            .and_then(|policy| policy.process.as_ref())
            .expect("requested process identity");
        assert_eq!(
            (
                requested.run_as_user.as_str(),
                requested.run_as_group.as_str()
            ),
            ("1000", "1000")
        );
        let config = grpc
            .get_sandbox_config(GetSandboxConfigRequest {
                workspace_scope: Some(raw::proto::workspace_selector("default")),
                name: name.clone(),
                supported_capabilities: Vec::new(),
            })
            .await
            .expect("effective config")
            .into_inner();
        let policy = config.policy.expect("effective policy");
        assert_eq!(
            policy.landlock.as_ref().expect("Landlock").compatibility,
            "hard_requirement"
        );
        let verified = verify_live_runtime(&client, &name, "default", &binding, &policy)
            .await
            .expect("live policy admission");
        assert_eq!(verified.policy_version, config.version);
    }
}
