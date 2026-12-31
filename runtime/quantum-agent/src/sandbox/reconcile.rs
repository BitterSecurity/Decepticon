//! Keep one OpenShell sandbox per engagement, at the approved RoE revision.
//!
//! Network rules can change in a running sandbox, so an approval that differs
//! only there is written as a new policy revision. Everything else is fixed at
//! sandbox start, so the old sandbox is deleted before its replacement exists.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use openshell_sdk::{DeleteOptions, ListOptions, OpenShellClient, raw};
use raw::proto::sandbox::v1::{GetSandboxConfigRequest, SandboxPolicy};
use raw::proto::{
    GetSandboxPolicyStatusRequest, GetSandboxPolicyStatusResponse, PolicyStatus, Sandbox,
    SandboxPhase, UpdateConfigRequest,
};

use super::policy::effective_policy_matches;
use super::provision::{
    BINDING_LABEL, RPC_TIMEOUT, create_and_await_ready, create_request, get_sandbox,
};

/// Names the owning engagement. Set at creation and never rewritten.
pub(super) const ENGAGEMENT_LABEL: &str = "decepticon-engagement";
/// Hash of the approved RoE bytes whose revision the sandbox carries.
const APPROVAL_ANNOTATION: &str = "decepticon-approval";
const DELETE_TIMEOUT: Duration = Duration::from_secs(120);
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
const LOAD_POLL: Duration = Duration::from_millis(500);
const UPDATE_ATTEMPTS: usize = 3;

/// The approved RoE that the engagement's sandbox must carry.
pub(super) struct Approved<'a> {
    pub workspace: &'a str,
    pub name: &'a str,
    pub engagement: &'a str,
    pub binding: &'a str,
    pub approval: &'a str,
    pub image: &'a str,
    pub policy: &'a SandboxPolicy,
}

impl Approved<'_> {
    /// The binding moves with each approval, so it lives in annotations, which
    /// `UpdateConfig` rewrites together with the policy revision.
    fn annotations(&self) -> HashMap<String, String> {
        HashMap::from([
            (BINDING_LABEL.into(), self.binding.into()),
            (APPROVAL_ANNOTATION.into(), self.approval.into()),
        ])
    }
}

pub(super) struct Listed {
    name: String,
    id: String,
    labels: HashMap<String, String>,
}

pub(super) struct Revision {
    version: u32,
    hash: String,
}

pub(super) enum UpdateError {
    /// The sandbox changed after it was read.
    Conflict,
    Failed(String),
}

/// The gateway calls reconciliation makes, separate so tests can fake them.
pub(super) trait Gateway {
    fn list(&self) -> impl Future<Output = Result<Vec<Listed>, String>> + Send;
    fn get(&self, name: &str) -> impl Future<Output = Result<Option<Sandbox>, String>> + Send;
    /// Returns only once the sandbox with this ID is gone.
    fn delete(&self, name: &str, id: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// Returns only once the new sandbox is ready.
    fn create(
        &self,
        request: raw::CreateSandboxRequest,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn effective_policy(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<SandboxPolicy, String>> + Send;
    fn update(
        &self,
        request: UpdateConfigRequest,
    ) -> impl Future<Output = Result<Revision, UpdateError>> + Send;
    fn revision(
        &self,
        name: &str,
        version: u32,
    ) -> impl Future<Output = Result<GetSandboxPolicyStatusResponse, String>> + Send;
    fn load_timeout(&self) -> Duration {
        LOAD_TIMEOUT
    }
}

enum Claim {
    /// The engagement's sandbox, under its stable name.
    Current,
    /// Provably this engagement's, under another name.
    Stale,
    /// May be this engagement's, so it is neither touched nor ignored.
    Unknown,
    Foreign,
}

fn claim(sandbox: &Listed, approved: &Approved<'_>) -> Claim {
    let named = sandbox.name == approved.name;
    match sandbox.labels.get(ENGAGEMENT_LABEL) {
        Some(owner) if owner == approved.engagement && named => Claim::Current,
        Some(owner) if owner == approved.engagement => Claim::Stale,
        _ if named => Claim::Unknown,
        Some(_) => Claim::Foreign,
        // Sandboxes named after the policy hash carry only the binding, which
        // proves ownership when it is the binding being approved now.
        None if sandbox.name.starts_with("dcpt-") => match sandbox.labels.get(BINDING_LABEL) {
            Some(binding) if binding == approved.binding => Claim::Stale,
            Some(_) => Claim::Unknown,
            None => Claim::Foreign,
        },
        None => Claim::Foreign,
    }
}

/// Leave exactly one sandbox for the engagement, carrying the approved
/// revision. The caller still verifies the live runtime before admitting it.
pub(super) async fn reconcile<G: Gateway>(
    gateway: &G,
    approved: &Approved<'_>,
) -> Result<(), String> {
    let mut current = false;
    let mut unknown = Vec::new();
    for sandbox in gateway.list().await? {
        match claim(&sandbox, approved) {
            Claim::Current => current = true,
            Claim::Stale => gateway.delete(&sandbox.name, &sandbox.id).await?,
            Claim::Unknown => unknown.push(sandbox.name),
            Claim::Foreign => {}
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "OpenShell sandbox ownership cannot be proven for {}; delete it before this engagement can run",
            unknown.join(", ")
        ));
    }
    if current && revise(gateway, approved).await? {
        return Ok(());
    }
    let mut request = create_request(
        approved.name,
        approved.workspace,
        approved.binding,
        approved.image,
        approved.policy.clone(),
    )?;
    request.labels = HashMap::from([(ENGAGEMENT_LABEL.into(), approved.engagement.into())]);
    request.annotations = approved.annotations();
    gateway.create(request).await
}

/// Move the existing sandbox to the approved revision. `Ok(false)` means it was
/// deleted, because it cannot take the change while running.
async fn revise<G: Gateway>(gateway: &G, approved: &Approved<'_>) -> Result<bool, String> {
    for _ in 0..UPDATE_ATTEMPTS {
        let Some(sandbox) = gateway.get(approved.name).await? else {
            return Ok(false);
        };
        let metadata = sandbox
            .metadata
            .as_ref()
            .ok_or("OpenShell sandbox has no metadata")?;
        // An earlier call wrote this revision, which may still be loading.
        if metadata
            .annotations
            .get(BINDING_LABEL)
            .is_some_and(|binding| binding == approved.binding)
        {
            // Version zero asks for the latest revision.
            let latest = gateway
                .revision(approved.name, 0)
                .await?
                .revision
                .ok_or("OpenShell policy revision is missing")?;
            let latest = Revision {
                version: latest.version,
                hash: latest.policy_hash,
            };
            await_loaded(gateway, approved.name, &latest).await?;
            return Ok(true);
        }
        let phase = sandbox.status.as_ref().map_or(0, |status| status.phase);
        let next = match SandboxPhase::try_from(phase) {
            Ok(SandboxPhase::Ready) => {
                let mut next = gateway.effective_policy(approved.name).await?;
                next.network_policies = approved.policy.network_policies.clone();
                next.network_middlewares = approved.policy.network_middlewares.clone();
                effective_policy_matches(&next, approved.policy)
                    .is_ok()
                    .then_some(next)
            }
            Ok(
                SandboxPhase::Error
                | SandboxPhase::Deleting
                | SandboxPhase::Stopped
                | SandboxPhase::Completed,
            ) => None,
            _ => return Err("OpenShell sandbox is not ready for the approved policy".into()),
        };
        let Some(policy) = next else {
            gateway.delete(approved.name, &metadata.id).await?;
            return Ok(false);
        };
        let request = UpdateConfigRequest {
            workspace_scope: Some(raw::proto::workspace_selector(approved.workspace)),
            sandbox: approved.name.into(),
            policy: Some(policy),
            expected_resource_version: metadata.resource_version,
            annotations: approved.annotations(),
            // The gateway never resolves the ID of a failed attempt, so a
            // reused ID could not be retried.
            request_id: uuid::Uuid::new_v4().to_string(),
            ..Default::default()
        };
        match gateway.update(request).await {
            Ok(revision) => {
                await_loaded(gateway, approved.name, &revision).await?;
                return Ok(true);
            }
            Err(UpdateError::Conflict) => {}
            Err(UpdateError::Failed(error)) => return Err(error),
        }
    }
    Err("OpenShell sandbox kept changing; the approved policy was not applied".into())
}

/// Wait until the sandbox reports that it enforces exactly this revision.
async fn await_loaded<G: Gateway>(
    gateway: &G,
    name: &str,
    wanted: &Revision,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + gateway.load_timeout();
    loop {
        let observed = gateway.revision(name, wanted.version).await?;
        let revision = observed
            .revision
            .ok_or("OpenShell policy revision is missing")?;
        match PolicyStatus::try_from(revision.status) {
            Ok(PolicyStatus::Loaded) if observed.active_version == wanted.version => {
                return if revision.policy_hash == wanted.hash {
                    Ok(())
                } else {
                    Err("OpenShell loaded a different policy than the approved one".into())
                };
            }
            Ok(PolicyStatus::Unspecified | PolicyStatus::Pending | PolicyStatus::Loaded) => {}
            Ok(PolicyStatus::Failed | PolicyStatus::Superseded) | Err(_) => {
                return Err(format!(
                    "OpenShell did not load the approved policy: {}",
                    revision.load_error
                ));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("OpenShell did not load the approved policy before timeout".into());
        }
        tokio::time::sleep(LOAD_POLL).await;
    }
}

pub(super) struct LiveGateway<'a> {
    pub client: &'a OpenShellClient,
    pub workspace: &'a str,
}

impl LiveGateway<'_> {
    async fn grpc(&self) -> Result<raw::AuthedGrpcClient, String> {
        self.client
            .raw_grpc_fresh()
            .await
            .map_err(|_| "OpenShell gateway authentication unavailable".to_string())
    }
}

async fn rpc<T, E: std::fmt::Display>(
    action: &str,
    call: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    tokio::time::timeout(RPC_TIMEOUT, call)
        .await
        .map_err(|_| format!("OpenShell {action} timed out; outcome may be unknown"))?
        .map_err(|error| format!("OpenShell {action} failed: {error}"))
}

impl Gateway for LiveGateway<'_> {
    async fn list(&self) -> Result<Vec<Listed>, String> {
        let scoped = self.client.workspace(self.workspace);
        let sandboxes = rpc(
            "sandbox listing",
            scoped.list_all_sandboxes(ListOptions::default()),
        )
        .await?;
        Ok(sandboxes
            .into_iter()
            .map(|sandbox| Listed {
                name: sandbox.name,
                id: sandbox.id,
                labels: sandbox.labels,
            })
            .collect())
    }

    async fn get(&self, name: &str) -> Result<Option<Sandbox>, String> {
        get_sandbox(self.client, name, self.workspace).await
    }

    async fn delete(&self, name: &str, id: &str) -> Result<(), String> {
        let scoped = self.client.workspace(self.workspace);
        let options = DeleteOptions {
            allow_missing: true,
        };
        rpc("sandbox deletion", scoped.delete_sandbox(name, options)).await?;
        scoped
            .wait_deleted(name, DELETE_TIMEOUT, Some(id))
            .await
            .map_err(|error| format!("OpenShell sandbox deletion is unconfirmed: {error}"))
    }

    async fn create(&self, request: raw::CreateSandboxRequest) -> Result<(), String> {
        create_and_await_ready(self.client, self.workspace, request).await
    }

    async fn effective_policy(&self, name: &str) -> Result<SandboxPolicy, String> {
        let request = GetSandboxConfigRequest {
            workspace_scope: Some(raw::proto::workspace_selector(self.workspace)),
            name: name.into(),
            supported_capabilities: Vec::new(),
        };
        rpc(
            "policy lookup",
            self.grpc().await?.get_sandbox_config(request),
        )
        .await?
        .into_inner()
        .policy
        .ok_or("OpenShell sandbox config has no policy".into())
    }

    async fn update(&self, request: UpdateConfigRequest) -> Result<Revision, UpdateError> {
        let mut grpc = self.grpc().await.map_err(UpdateError::Failed)?;
        let response = tokio::time::timeout(RPC_TIMEOUT, grpc.update_config(request))
            .await
            .map_err(|_| {
                UpdateError::Failed(
                    "OpenShell policy update timed out; outcome may be unknown".into(),
                )
            })?
            .map_err(|status| match status.code() {
                tonic::Code::Aborted => UpdateError::Conflict,
                _ => UpdateError::Failed(format!("OpenShell policy update failed: {status}")),
            })?
            .into_inner();
        Ok(Revision {
            version: response.version,
            hash: response.policy_hash,
        })
    }

    async fn revision(
        &self,
        name: &str,
        version: u32,
    ) -> Result<GetSandboxPolicyStatusResponse, String> {
        let request = GetSandboxPolicyStatusRequest {
            workspace_scope: Some(raw::proto::workspace_selector(self.workspace)),
            sandbox: name.into(),
            version,
            ..Default::default()
        };
        Ok(rpc(
            "policy status",
            self.grpc().await?.get_sandbox_policy_status(request),
        )
        .await?
        .into_inner())
    }
}

#[cfg(test)]
mod tests;
