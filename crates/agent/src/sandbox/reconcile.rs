//! Keep one OpenShell sandbox per engagement, at the approved RoE revision.
//!
//! The sandbox is created once and never replaced. Network rules can change in a
//! running sandbox, so an approval that differs only there is written as a new
//! policy revision. Any other difference, and a sandbox that is gone or dead, is
//! refused until an operator acts.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::future::Future;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use openshell_sdk::{ListOptions, OpenShellClient, raw};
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
    /// Exists once the engagement has had its sandbox, which the gateway cannot
    /// say after that sandbox is gone.
    pub record: &'a Path,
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
    /// May be this engagement's, so it is neither used nor ignored.
    Unproven,
    Foreign,
}

fn claim(sandbox: &Listed, approved: &Approved<'_>) -> Claim {
    let named = sandbox.name == approved.name;
    match sandbox.labels.get(ENGAGEMENT_LABEL) {
        Some(owner) if owner == approved.engagement && named => Claim::Current,
        Some(owner) if owner == approved.engagement => Claim::Unproven,
        _ if named => Claim::Unproven,
        Some(_) => Claim::Foreign,
        // Sandboxes named after the policy hash carry only a binding, which
        // names no engagement.
        None if sandbox.name.starts_with("dcpt-") && sandbox.labels.contains_key(BINDING_LABEL) => {
            Claim::Unproven
        }
        None => Claim::Foreign,
    }
}

/// Every state that could only be resolved by replacing the sandbox ends here.
fn refused(name: &str, problem: &str) -> String {
    format!(
        "OpenShell sandbox {name} {problem}; this engagement needs a new engagement or an explicit operator reset"
    )
}

fn gone(name: &str) -> String {
    refused(name, "is gone and is not recreated")
}

fn is_recorded(record: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(record) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("OpenShell sandbox record cannot be read: {error}")),
    }
}

/// `create_new` never follows a link, and an existing record already says enough.
fn write_record(record: &Path) -> Result<(), String> {
    match OpenOptions::new().write(true).create_new(true).open(record) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!(
            "OpenShell sandbox record cannot be written: {error}"
        )),
    }
}

/// Bring the engagement's one sandbox to the approved revision, creating it only
/// if the engagement never had one. The caller still verifies the live runtime
/// before admitting it.
pub(super) async fn reconcile<G: Gateway>(
    gateway: &G,
    approved: &Approved<'_>,
) -> Result<(), String> {
    // Read before listing, so a sandbox created meanwhile cannot look missing.
    let recorded = is_recorded(approved.record)?;
    let mut current = false;
    let mut unproven = Vec::new();
    for sandbox in gateway.list().await? {
        match claim(&sandbox, approved) {
            Claim::Current => current = true,
            Claim::Unproven => unproven.push(sandbox.name),
            Claim::Foreign => {}
        }
    }
    if current {
        write_record(approved.record)?;
    }
    if !unproven.is_empty() {
        return Err(format!(
            "OpenShell sandbox ownership cannot be proven for {}; nothing was deleted, and an operator has to remove it before this engagement can run",
            unproven.join(", ")
        ));
    }
    if current {
        return revise(gateway, approved).await;
    }
    if recorded {
        return Err(gone(approved.name));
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
    let created = gateway.create(request).await;
    // A sandbox that never became ready still exists, so it is not replaced.
    if created.is_ok() || matches!(gateway.get(approved.name).await, Ok(Some(_))) {
        write_record(approved.record)?;
    }
    created
}

/// Move the existing sandbox to the approved revision, which only its network
/// rules can follow while it runs.
async fn revise<G: Gateway>(gateway: &G, approved: &Approved<'_>) -> Result<(), String> {
    for _ in 0..UPDATE_ATTEMPTS {
        let Some(sandbox) = gateway.get(approved.name).await? else {
            return Err(gone(approved.name));
        };
        let metadata = sandbox
            .metadata
            .as_ref()
            .ok_or("OpenShell sandbox has no metadata")?;
        let phase =
            SandboxPhase::try_from(sandbox.status.as_ref().map_or(0, |status| status.phase));
        if let Ok(
            dead @ (SandboxPhase::Error
            | SandboxPhase::Deleting
            | SandboxPhase::Stopped
            | SandboxPhase::Completed),
        ) = phase
        {
            return Err(refused(approved.name, &format!("is in the {dead:?} phase")));
        }
        let image = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.template.as_ref())
            .map_or("", |template| template.image.as_str());
        if image != approved.image {
            return Err(refused(
                approved.name,
                &format!("runs image {image}, not {}", approved.image),
            ));
        }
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
            return await_loaded(gateway, approved.name, &latest).await;
        }
        if phase != Ok(SandboxPhase::Ready) {
            return Err("OpenShell sandbox is not ready for the approved policy".into());
        }
        let mut policy = gateway.effective_policy(approved.name).await?;
        policy.network_policies = approved.policy.network_policies.clone();
        policy.network_middlewares = approved.policy.network_middlewares.clone();
        if effective_policy_matches(&policy, approved.policy).is_err() {
            return Err(refused(
                approved.name,
                "differs from the approved policy outside its network rules",
            ));
        }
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
            Ok(revision) => return await_loaded(gateway, approved.name, &revision).await,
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
                labels: sandbox.labels,
            })
            .collect())
    }

    async fn get(&self, name: &str) -> Result<Option<Sandbox>, String> {
        get_sandbox(self.client, name, self.workspace).await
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
