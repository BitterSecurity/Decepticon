//! Work-owned OpenShell namespace and sandbox provisioning boundary.
//! The work binding is process-local and has no desktop or graph caller yet.

use std::{collections::HashMap, sync::Arc};

use chrono::Utc;
use openshell_sdk::{ListOptions, OpenShellClient, SandboxRef, WorkspaceRef, raw};

use super::admission::{VerifiedRuntime, verify_live_runtime};
use super::client::SandboxDaemonClient;
use super::daemon::start_managed_daemon_in_sandbox;
use super::policy::compiled_to_proto;
use super::provision::{RPC_TIMEOUT, await_ready, create_request, get_sandbox};
use super::roe::{PolicyOptions, read_workspace_policy, sandbox_binding_digest};
use super::transport::{OpenShellAdmission, OpenShellTransport};
use super::work_admission::WorkAdmissionSource;
use crate::work_store::{ClaimedWorkRun, WorkId, WorkSandboxIdentity, WorkStore};

const WORK_LABEL: &str = "decepticon-work-id";
const OWNER_LABEL: &str = "decepticon-owner-nonce";

fn require_pinned_image(image: &str) -> Result<(), String> {
    let Some((repository, digest)) = image.rsplit_once("@sha256:") else {
        return Err("Work sandbox image must be pinned by SHA-256 digest".into());
    };
    if repository.is_empty()
        || digest.len() != 64
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Work sandbox image has an invalid SHA-256 digest".into());
    }
    Ok(())
}

pub struct WorkSandboxResolver {
    client: OpenShellClient,
    image: String,
    options: PolicyOptions,
}

#[derive(Clone, Debug)]
pub enum WorkSandboxInventory {
    MissingWorkspace,
    Empty,
    Existing(SandboxRef),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSandboxObservation {
    pub identity: WorkSandboxIdentity,
    pub runtime: VerifiedRuntime,
}

pub struct WorkBinding {
    pub source: Arc<WorkAdmissionSource>,
    pub transport: Arc<OpenShellTransport>,
    pub daemon: Arc<SandboxDaemonClient>,
    pub sandbox_name: String,
}

/// Graph-facing tools for one claimed work. OpenShell already isolates each
/// work in its own sandbox, whose filesystem root is `/workspace`.
#[derive(Clone)]
pub struct WorkToolScope {
    binding: Arc<WorkBinding>,
}

impl WorkToolScope {
    pub const GRAPH_WORKSPACE: &'static str = crate::workspace::WORK_GRAPH_WORKSPACE;

    pub fn new(binding: Arc<WorkBinding>) -> Self {
        Self { binding }
    }

    pub fn graph_workspace(&self) -> &'static str {
        Self::GRAPH_WORKSPACE
    }

    pub fn require_workspace(workspace: &str) -> Result<(), String> {
        if workspace == Self::GRAPH_WORKSPACE {
            Ok(())
        } else {
            Err("Work tool workspace does not match the claimed sandbox".into())
        }
    }

    pub fn require_workspace_path(workspace: Option<&str>) -> Result<(), String> {
        Self::require_workspace(workspace.unwrap_or(""))
    }

    pub fn daemon_for_workspace(
        &self,
        workspace: &str,
    ) -> Result<Arc<SandboxDaemonClient>, String> {
        Self::require_workspace(workspace)?;
        Ok(self.binding.daemon.clone())
    }

    pub(crate) fn binding(&self) -> Arc<WorkBinding> {
        self.binding.clone()
    }
}

fn daemon_receipt_matches(
    receipt: &OpenShellAdmission,
    workspace: &str,
    approval_hash: &str,
    binding_id: &str,
    now: f64,
) -> bool {
    receipt.ready
        && receipt.expires_at > now
        && receipt.workspace == workspace
        && receipt.approval_hash == approval_hash
        && receipt.binding_id == binding_id
}

impl WorkBinding {
    pub async fn attach(
        store: WorkStore,
        resolver: Arc<WorkSandboxResolver>,
        claim: ClaimedWorkRun,
    ) -> Result<Self, String> {
        let result = Self::attach_current(&store, &resolver, &claim).await;
        if result.is_err() {
            store
                .mark_claim_attention(&claim.intent.work_id, &claim.intent.id, &claim.generation)
                .await
                .map_err(|error| {
                    format!("Work binding failed and run attention could not be recorded: {error}")
                })?;
        }
        result
    }

    async fn attach_current(
        store: &WorkStore,
        resolver: &Arc<WorkSandboxResolver>,
        claim: &ClaimedWorkRun,
    ) -> Result<Self, String> {
        let current = store
            .claimed_run_at(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                Utc::now(),
            )
            .await
            .map_err(|_| "Work run claim changed or expired".to_string())?;
        if current != *claim {
            return Err("Work run claim changed".into());
        }
        let provisioned_runtime = resolver.ensure_approved(store, claim).await?;
        let current = store
            .claimed_run_at(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                Utc::now(),
            )
            .await
            .map_err(|_| "Work run claim changed or expired".to_string())?;
        if current != *claim {
            return Err("Work run claim changed".into());
        }
        let source =
            WorkAdmissionSource::attach(store.clone(), resolver.clone(), claim.clone()).await?;
        let observation = source.original_observation();
        if observation.runtime != provisioned_runtime {
            return Err("Work sandbox runtime changed during binding".into());
        }
        let identity = &observation.identity;
        let path = identity
            .window
            .snapshot
            .canonical_workspace
            .to_str()
            .ok_or("Work workspace path is not UTF-8")?;
        let policy = read_workspace_policy(path, &resolver.options)?;
        if policy.approval_hash != claim.intent.roe_sha256
            || policy.compiled.canonical_hash != claim.intent.policy_sha256
        {
            return Err("Work policy does not match claimed run".into());
        }
        let workspace = identity.openshell_workspace.clone();
        let sandbox_name = identity.sandbox_name.clone();
        let approval_hash = claim.intent.roe_sha256.clone();
        let binding_id = format!("work-run-{}-{}", claim.intent.id, claim.generation);
        let guard_source = source.clone();
        let guard_workspace = workspace.clone();
        let guard_hash = approval_hash.clone();
        let guard = move || {
            let source = guard_source.clone();
            let workspace = guard_workspace.clone();
            let approval_hash = guard_hash.clone();
            let binding_id = binding_id.clone();
            async move {
                let mut receipt = (source.current_reader())().await?;
                let now = Utc::now().timestamp_millis() as f64 / 1000.0;
                if receipt.expires_at <= now {
                    receipt = (source.renew_reader())().await?;
                }
                if !daemon_receipt_matches(
                    &receipt,
                    &workspace,
                    &approval_hash,
                    &binding_id,
                    Utc::now().timestamp_millis() as f64 / 1000.0,
                ) {
                    return Err("Work daemon admission changed or expired".into());
                }
                Ok(())
            }
        };
        start_managed_daemon_in_sandbox(
            &resolver.client,
            &workspace,
            &sandbox_name,
            &policy.approved_roe,
            &approval_hash,
            guard,
        )
        .await?;
        let current = (source.current_reader())().await?;
        if current.expires_at <= Utc::now().timestamp_millis() as f64 / 1000.0 {
            return Err("Work admission expired after daemon readiness".into());
        }
        let transport = Arc::new(
            OpenShellTransport::new(
                resolver.client.clone(),
                sandbox_name.clone(),
                current,
                source.current_reader(),
                Some(source.renew_reader()),
            )
            .await?,
        );
        let daemon = Arc::new(SandboxDaemonClient::new(transport.clone()));
        Ok(Self {
            source,
            transport,
            daemon,
            sandbox_name,
        })
    }
}

impl WorkSandboxResolver {
    /// Observe an already provisioned work sandbox. This path never creates one.
    pub async fn observe_existing(
        &self,
        store: &WorkStore,
        id: &WorkId,
    ) -> Result<WorkSandboxObservation, String> {
        let identity = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval or time window unavailable".to_string())?;
        let local = identity
            .window
            .snapshot
            .canonical_workspace
            .to_str()
            .ok_or("Work workspace path is not UTF-8")?;
        let policy = read_workspace_policy(local, &self.options)?;
        if policy.approval_hash != identity.window.snapshot.roe_sha256
            || policy.compiled.canonical_hash != identity.window.snapshot.policy_sha256
        {
            return Err("Work policy does not match approved receipt".into());
        }
        let compiled = compiled_to_proto(&policy.compiled)?;
        let binding = sandbox_binding_digest(
            local,
            &policy.compiled.canonical_hash,
            &policy.approval_hash,
        )?;
        self.check_current(store, id, &identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox is not unique and ready".into());
        }
        self.check_image(&identity).await?;
        let runtime = verify_live_runtime(
            &self.client,
            &identity.sandbox_name,
            &identity.openshell_workspace,
            &binding,
            &compiled,
        )
        .await?;
        self.check_current(store, id, &identity).await?;
        self.check_image(&identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox inventory changed".into());
        }
        self.check_current(store, id, &identity).await?;
        Ok(WorkSandboxObservation { identity, runtime })
    }
    pub fn new(
        client: OpenShellClient,
        image: String,
        options: PolicyOptions,
    ) -> Result<Self, String> {
        require_pinned_image(&image)?;
        Ok(Self {
            client,
            image,
            options,
        })
    }

    pub fn image(&self) -> &str {
        &self.image
    }

    /// Provision only while this exact claimed run remains current.
    pub(crate) async fn ensure_approved(
        &self,
        store: &WorkStore,
        claim: &ClaimedWorkRun,
    ) -> Result<VerifiedRuntime, String> {
        let id = &claim.intent.work_id;
        let identity = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval is unavailable".to_string())?;
        let local = identity
            .window
            .snapshot
            .canonical_workspace
            .to_str()
            .ok_or("Work workspace path is not UTF-8")?;
        let policy = read_workspace_policy(local, &self.options)?;
        if policy.approval_hash != identity.window.snapshot.roe_sha256
            || policy.compiled.canonical_hash != identity.window.snapshot.policy_sha256
        {
            return Err("Work policy does not match approved receipt".into());
        }
        let compiled = compiled_to_proto(&policy.compiled)?;
        let binding = sandbox_binding_digest(
            local,
            &policy.compiled.canonical_hash,
            &policy.approval_hash,
        )?;
        self.check_claim_current(store, claim, &identity).await?;
        if matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::MissingWorkspace
        ) {
            self.check_claim_current(store, claim, &identity).await?;
            let mut grpc = self.client.raw_grpc_fresh().await.map_err(|_| {
                "OpenShell workspace creation authentication unavailable".to_string()
            })?;
            self.check_claim_current(store, claim, &identity).await?;
            let request = raw::CreateWorkspaceRequest {
                request_id: String::new(),
                name: identity.openshell_workspace.clone(),
                labels: owner_labels(&identity),
            };
            let result = tokio::time::timeout(RPC_TIMEOUT, grpc.create_workspace(request)).await;
            // A timeout or conflict has an unknown outcome. Inventory decides.
            if !matches!(result, Ok(Ok(_))) {
                self.check_claim_current(store, claim, &identity).await?;
                if matches!(
                    self.inspect(&identity).await?,
                    WorkSandboxInventory::MissingWorkspace
                ) {
                    return Err("OpenShell work workspace creation outcome is unknown".into());
                }
            }
        }
        self.check_claim_current(store, claim, &identity).await?;
        let inventory = self.inspect(&identity).await?;
        if matches!(inventory, WorkSandboxInventory::MissingWorkspace) {
            return Err("OpenShell work workspace is missing".into());
        }
        if matches!(inventory, WorkSandboxInventory::Empty) {
            let mut request = create_request(
                &identity.sandbox_name,
                &identity.openshell_workspace,
                &binding,
                &self.image,
                compiled.clone(),
            )?;
            request.labels.extend(owner_labels(&identity));
            self.check_claim_current(store, claim, &identity).await?;
            let mut grpc =
                self.client.raw_grpc_fresh().await.map_err(|_| {
                    "OpenShell sandbox creation authentication unavailable".to_string()
                })?;
            self.check_claim_current(store, claim, &identity).await?;
            let outcome = tokio::time::timeout(RPC_TIMEOUT, grpc.create_sandbox(request)).await;
            if !matches!(outcome, Ok(Ok(_))) {
                self.check_claim_current(store, claim, &identity).await?;
                if !matches!(
                    self.inspect(&identity).await?,
                    WorkSandboxInventory::Existing(_)
                ) {
                    return Err("OpenShell work sandbox creation outcome is unknown".into());
                }
            }
            await_ready(
                &self.client,
                &identity.sandbox_name,
                &identity.openshell_workspace,
            )
            .await?;
        }
        self.check_claim_current(store, claim, &identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox inventory changed".into());
        }
        self.check_image(&identity).await?;
        let runtime = verify_live_runtime(
            &self.client,
            &identity.sandbox_name,
            &identity.openshell_workspace,
            &binding,
            &compiled,
        )
        .await?;
        self.check_claim_current(store, claim, &identity).await?;
        self.check_image(&identity).await?;
        if !matches!(
            self.inspect(&identity).await?,
            WorkSandboxInventory::Existing(_)
        ) {
            return Err("OpenShell work sandbox inventory changed".into());
        }
        // The image and inventory reads above are asynchronous. The approval
        // or window can change while either read is in flight.
        self.check_claim_current(store, claim, &identity).await?;
        Ok(runtime)
    }

    async fn check_claim_current(
        &self,
        store: &WorkStore,
        claim: &ClaimedWorkRun,
        identity: &WorkSandboxIdentity,
    ) -> Result<(), String> {
        self.check_current(store, &claim.intent.work_id, identity)
            .await?;
        let current = store
            .claimed_run_at(
                &claim.intent.work_id,
                &claim.intent.id,
                &claim.generation,
                Utc::now(),
            )
            .await
            .map_err(|_| "Work run claim changed or expired".to_string())?;
        if current != *claim {
            return Err("Work run claim changed".into());
        }
        Ok(())
    }

    async fn check_image(&self, identity: &WorkSandboxIdentity) -> Result<(), String> {
        let sandbox = get_sandbox(
            &self.client,
            &identity.sandbox_name,
            &identity.openshell_workspace,
        )
        .await?
        .ok_or("OpenShell work sandbox disappeared")?;
        let image = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.template.as_ref())
            .map(|template| template.image.as_str());
        if image != Some(self.image.as_str()) {
            return Err("OpenShell work sandbox image changed".into());
        }
        Ok(())
    }

    async fn check_current(
        &self,
        store: &WorkStore,
        id: &WorkId,
        expected: &WorkSandboxIdentity,
    ) -> Result<(), String> {
        let current = store
            .sandbox_identity_at(id, Utc::now())
            .await
            .map_err(|_| "Work approval or time window changed".to_string())?;
        if &current != expected || Utc::now() >= current.window.valid_until {
            return Err("Work approval or time window changed".into());
        }
        Ok(())
    }

    /// Read every workspace and every sandbox in the selected namespace. A
    /// foreign sandbox still counts; filtering by owner would hide duplicates.
    pub async fn inspect(
        &self,
        identity: &WorkSandboxIdentity,
    ) -> Result<WorkSandboxInventory, String> {
        let workspaces = self
            .client
            .list_all_workspaces(ListOptions::default())
            .await
            .map_err(|_| "OpenShell work workspace inventory unavailable".to_string())?;
        let mut matches = workspaces
            .iter()
            .filter(|entry| entry.name == identity.openshell_workspace);
        let workspace = matches.next();
        if matches.next().is_some() {
            return Err("OpenShell work workspace inventory is ambiguous".into());
        }
        let Some(workspace) = workspace else {
            return Ok(WorkSandboxInventory::MissingWorkspace);
        };
        verify_workspace(workspace, identity)?;
        let sandboxes = self
            .client
            .workspace(&identity.openshell_workspace)
            .list_all_sandboxes(ListOptions::default())
            .await
            .map_err(|_| "OpenShell work sandbox inventory unavailable".to_string())?;
        classify_sandboxes(sandboxes, identity)
    }
}

pub fn owner_labels(identity: &WorkSandboxIdentity) -> HashMap<String, String> {
    HashMap::from([
        (
            WORK_LABEL.into(),
            identity.window.snapshot.work_id.as_str().into(),
        ),
        (OWNER_LABEL.into(), identity.owner_nonce.clone()),
    ])
}

fn verify_workspace(
    workspace: &WorkspaceRef,
    identity: &WorkSandboxIdentity,
) -> Result<(), String> {
    if workspace.name != identity.openshell_workspace
        || workspace.phase != "Active"
        || !owner_labels(identity)
            .iter()
            .all(|(key, value)| workspace.labels.get(key) == Some(value))
    {
        return Err("OpenShell work workspace identity changed".into());
    }
    Ok(())
}

fn classify_sandboxes(
    mut sandboxes: Vec<SandboxRef>,
    identity: &WorkSandboxIdentity,
) -> Result<WorkSandboxInventory, String> {
    let existing = classify_sandbox_metadata(
        sandboxes.iter().map(|sandbox| {
            (
                sandbox.name.as_str(),
                sandbox.workspace.as_str(),
                &sandbox.labels,
            )
        }),
        identity,
    )?;
    if existing {
        Ok(WorkSandboxInventory::Existing(
            sandboxes.pop().expect("one sandbox"),
        ))
    } else {
        Ok(WorkSandboxInventory::Empty)
    }
}

fn classify_sandbox_metadata<'a>(
    entries: impl Iterator<Item = (&'a str, &'a str, &'a HashMap<String, String>)>,
    identity: &WorkSandboxIdentity,
) -> Result<bool, String> {
    let mut found = false;
    let owner = owner_labels(identity);
    for (name, workspace, labels) in entries {
        if found {
            return Err("OpenShell work workspace contains multiple sandboxes".into());
        }
        found = true;
        if name != identity.sandbox_name
            || workspace != identity.openshell_workspace
            || !owner
                .iter()
                .all(|(key, value)| labels.get(key) == Some(value))
        {
            return Err("OpenShell work sandbox identity changed".into());
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::{
        WorkToolScope, classify_sandbox_metadata, daemon_receipt_matches, owner_labels,
        require_pinned_image,
    };
    use crate::sandbox::transport::OpenShellAdmission;

    #[test]
    fn graph_workspace_requires_explicit_sandbox_root() {
        assert!(WorkToolScope::require_workspace_path(Some("/workspace")).is_ok());
        for path in [
            None,
            Some(""),
            Some("/workspace/other"),
            Some("/owned/workspace"),
        ] {
            assert!(WorkToolScope::require_workspace_path(path).is_err());
        }
    }

    #[test]
    fn daemon_receipt_requires_exact_unexpired_work_binding() {
        let mut receipt = OpenShellAdmission {
            binding_id: "work-run-intent-generation".into(),
            sandbox_id: "sandbox-id".into(),
            workspace: "work-space".into(),
            runtime_generation: "runtime".into(),
            approval_hash: "roe-hash".into(),
            effective_policy_hash: "policy-hash".into(),
            expires_at: 100.0,
            ready: true,
        };
        assert!(daemon_receipt_matches(
            &receipt,
            "work-space",
            "roe-hash",
            "work-run-intent-generation",
            99.0
        ));
        assert!(!daemon_receipt_matches(
            &receipt,
            "work-space",
            "roe-hash",
            "work-run-intent-generation",
            100.0
        ));
        assert!(!daemon_receipt_matches(
            &receipt,
            "other-space",
            "roe-hash",
            "work-run-intent-generation",
            99.0
        ));
        assert!(!daemon_receipt_matches(
            &receipt,
            "work-space",
            "other-hash",
            "work-run-intent-generation",
            99.0
        ));
        assert!(!daemon_receipt_matches(
            &receipt,
            "work-space",
            "roe-hash",
            "other-binding",
            99.0
        ));
        receipt.ready = false;
        assert!(!daemon_receipt_matches(
            &receipt,
            "work-space",
            "roe-hash",
            "work-run-intent-generation",
            99.0
        ));
    }
    use crate::work_store::{
        WorkAdmissionSnapshot, WorkId, WorkSandboxIdentity, WorkWindowObservation,
    };
    use chrono::{DateTime, Utc};
    use std::{collections::HashMap, path::PathBuf, str::FromStr};

    fn identity() -> WorkSandboxIdentity {
        let work_id = WorkId::from_str("work-123e4567-e89b-42d3-a456-426614174000").unwrap();
        WorkSandboxIdentity {
            window: WorkWindowObservation {
                snapshot: WorkAdmissionSnapshot {
                    work_id,
                    canonical_workspace: PathBuf::from("/owned/workspace"),
                    candidate_id: "candidate".into(),
                    roe_sha256: "roe".into(),
                    policy_sha256: "policy".into(),
                    context_turn_sequence: 1,
                },
                valid_until: DateTime::parse_from_rfc3339("2026-12-16T17:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            },
            owner_nonce: "123e4567-e89b-42d3-a456-426614174001".into(),
            openshell_workspace: "dcptw-123e4567-e89b-42d3-a456-426614174000".into(),
            sandbox_name: "dcpt-123e4567-e89b-42d3-a456-426614174000".into(),
        }
    }

    #[test]
    fn work_image_requires_a_complete_digest_pin() {
        let digest = "a".repeat(64);
        assert!(require_pinned_image(&format!("registry.example/sandbox@sha256:{digest}")).is_ok());
        assert!(require_pinned_image("registry.example/sandbox:latest").is_err());
        assert!(require_pinned_image(&format!("@sha256:{digest}")).is_err());
        assert!(require_pinned_image("registry.example/sandbox@sha256:abcd").is_err());
    }

    #[test]
    fn inventory_counts_every_entry_and_rejects_foreign_or_duplicate_sandboxes() {
        let identity = identity();
        let labels = owner_labels(&identity);
        let valid = || {
            (
                identity.sandbox_name.as_str(),
                identity.openshell_workspace.as_str(),
                &labels,
            )
        };
        assert!(!classify_sandbox_metadata(std::iter::empty(), &identity).unwrap());
        assert!(classify_sandbox_metadata(std::iter::once(valid()), &identity).unwrap());
        assert!(
            classify_sandbox_metadata([valid(), valid()].into_iter(), &identity,)
                .unwrap_err()
                .contains("multiple")
        );
        let foreign = HashMap::new();
        assert!(
            classify_sandbox_metadata(
                std::iter::once((
                    identity.sandbox_name.as_str(),
                    identity.openshell_workspace.as_str(),
                    &foreign,
                )),
                &identity,
            )
            .is_err()
        );
        assert!(
            classify_sandbox_metadata(
                std::iter::once((
                    "other-sandbox",
                    identity.openshell_workspace.as_str(),
                    &labels
                )),
                &identity,
            )
            .is_err()
        );
    }
}
