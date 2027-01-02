use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use openshell_sdk::{OpenShellClient, raw};
use raw::proto::sandbox::v1::SandboxPolicy;
use serde_json::Value;

use super::admission::{
    ExactRuntimeIdentity, LiveRuntimeError, VerifiedRuntime, sandbox_phase_is_successful,
    verify_live_runtime_typed, verify_ready_runtime_typed,
};
use super::policy::compiled_to_proto;
use super::roe::{PolicyOptions, compile_openshell_policy, sandbox_binding_digest};
use crate::work_store::{
    BoundSandboxAuthorization, RuntimeAttachError, RuntimeConflict, SandboxAttentionReason,
    SandboxBinding, SandboxBindingInput, SandboxReconciliationClaim, WorkStore, WorkStoreError,
};

const BINDING_LABEL: &str = "decepticon-binding";
const WORK_ID_LABEL: &str = "decepticon-work-id";
const OWNER_NONCE_LABEL: &str = "decepticon-owner-nonce";
const INTENT_ID_LABEL: &str = "decepticon-intent-id";
const PAGE_SIZE: i32 = 1_000;
const RPC_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub struct WorkSandboxTarget {
    pub workspace_name: String,
    pub sandbox_name: String,
    pub labels: HashMap<String, String>,
    pub image: String,
    pub request_id: String,
    pub binding_digest: String,
    pub compiled_policy: SandboxPolicy,
}

impl WorkSandboxTarget {
    pub fn from_claim(claim: &SandboxReconciliationClaim) -> Result<Self, WorkStoreError> {
        let document: Value = serde_json::from_slice(&claim.roe_document)
            .map_err(|_| WorkStoreError::NeedsAttention)?;
        let machine = document
            .get("machine_enforcement")
            .ok_or(WorkStoreError::NeedsAttention)?;
        let options =
            PolicyOptions::from_environment().map_err(|_| WorkStoreError::NeedsAttention)?;
        let compiled = compile_openshell_policy(machine, &options);
        if !compiled.errors.is_empty()
            || !compiled.warnings.is_empty()
            || compiled.canonical_hash != claim.intent.policy_sha256
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let compiled_policy =
            compiled_to_proto(&compiled).map_err(|_| WorkStoreError::NeedsAttention)?;
        let workspace = claim
            .canonical_workspace
            .to_str()
            .ok_or(WorkStoreError::InvalidInput("non-UTF-8 workspace path"))?;
        let binding_digest = sandbox_binding_digest(
            workspace,
            &claim.intent.policy_sha256,
            &claim.intent.roe_sha256,
        )
        .map_err(|_| WorkStoreError::NeedsAttention)?;
        let (workspace_name, sandbox_name) = claim.resource_names();
        let labels = HashMap::from([
            (BINDING_LABEL.into(), binding_digest.clone()),
            (WORK_ID_LABEL.into(), claim.intent.work_id.as_str().into()),
            (OWNER_NONCE_LABEL.into(), claim.intent.owner_nonce.clone()),
            (INTENT_ID_LABEL.into(), claim.intent.id.clone()),
        ]);
        Ok(Self {
            workspace_name,
            sandbox_name,
            labels,
            image: claim.intent.sandbox_image.as_str().into(),
            request_id: claim.attempt_id.clone(),
            binding_digest,
            compiled_policy,
        })
    }

    pub fn from_authorization(
        authorization: &BoundSandboxAuthorization,
    ) -> Result<Self, RuntimeAttachError> {
        let document: Value = serde_json::from_slice(&authorization.roe_document)
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::PathIntent))?;
        let machine = document
            .get("machine_enforcement")
            .ok_or(RuntimeAttachError::Conflict(RuntimeConflict::PathIntent))?;
        let options = PolicyOptions::from_environment()
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::Policy))?;
        let compiled = compile_openshell_policy(machine, &options);
        if !compiled.errors.is_empty()
            || !compiled.warnings.is_empty()
            || compiled.canonical_hash != authorization.intent.policy_sha256
        {
            return Err(RuntimeAttachError::Conflict(RuntimeConflict::Policy));
        }
        let compiled_policy = compiled_to_proto(&compiled)
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::Policy))?;
        let labels = HashMap::from([
            (
                BINDING_LABEL.into(),
                authorization.binding.binding_digest.clone(),
            ),
            (
                WORK_ID_LABEL.into(),
                authorization.intent.work_id.as_str().into(),
            ),
            (
                OWNER_NONCE_LABEL.into(),
                authorization.intent.owner_nonce.clone(),
            ),
            (INTENT_ID_LABEL.into(), authorization.intent.id.clone()),
        ]);
        Ok(Self {
            workspace_name: authorization.binding.workspace_name.clone(),
            sandbox_name: authorization.binding.sandbox_name.clone(),
            labels,
            image: authorization.intent.sandbox_image.as_str().into(),
            request_id: String::new(),
            binding_digest: authorization.binding.binding_digest.clone(),
            compiled_policy,
        })
    }

    fn workspace_request(&self) -> raw::CreateWorkspaceRequest {
        raw::CreateWorkspaceRequest {
            name: self.workspace_name.clone(),
            labels: self.labels.clone(),
            request_id: self.request_id.clone(),
        }
    }

    fn sandbox_request(&self) -> raw::CreateSandboxRequest {
        raw::CreateSandboxRequest {
            workspace_scope: Some(raw::proto::workspace_selector(&self.workspace_name)),
            spec: Some(raw::ProtoSandboxSpec {
                template: Some(raw::SandboxTemplate {
                    image: self.image.clone(),
                    ..Default::default()
                }),
                policy: Some(self.compiled_policy.clone()),
                ..Default::default()
            }),
            name: self.sandbox_name.clone(),
            labels: self.labels.clone(),
            request_id: self.request_id.clone(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedWorkspace {
    pub id: String,
    pub name: String,
    pub labels: HashMap<String, String>,
    pub active: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedSandbox {
    pub id: String,
    pub name: String,
    pub workspace: String,
    pub labels: HashMap<String, String>,
    pub image: String,
    pub phase: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSandboxInventory {
    pub workspaces: Vec<ObservedWorkspace>,
    pub sandboxes: Vec<ObservedSandbox>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconcileFailure {
    Retryable(ReconcileRetryReason),
    NeedsAttention(SandboxAttentionReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconcileRetryReason {
    WorkspaceNotObserved,
    SandboxNotObserved,
    SandboxNotReady,
    GatewayUnavailable,
}

impl ReconcileRetryReason {
    pub fn is_progress(self) -> bool {
        matches!(
            self,
            Self::WorkspaceNotObserved | Self::SandboxNotObserved | Self::SandboxNotReady
        )
    }
}

impl std::fmt::Display for ReconcileRetryReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self {
            Self::WorkspaceNotObserved => "workspace_not_observed",
            Self::SandboxNotObserved => "sandbox_not_observed",
            Self::SandboxNotReady => "sandbox_not_ready",
            Self::GatewayUnavailable => "gateway_unavailable",
        };
        formatter.write_str(reason)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconcileOutcome {
    Bound(Box<SandboxBinding>),
    Retryable(ReconcileRetryReason),
}

pub type ReconciliationRunner = Arc<
    dyn Fn(
            WorkStore,
            SandboxReconciliationClaim,
        ) -> BoxFuture<'static, Result<ReconcileOutcome, WorkStoreError>>
        + Send
        + Sync,
>;

pub fn openshell_reconciliation_runner(client: OpenShellClient) -> ReconciliationRunner {
    Arc::new(move |store: WorkStore, claim: SandboxReconciliationClaim| {
        let client = client.clone();
        Box::pin(async move {
            let mut boundary = OpenShellWorkBoundary::new(&client);
            reconcile_once(&store, &claim, &mut boundary).await
        })
    })
}

pub trait WorkSandboxBoundary {
    fn inventory(
        &mut self,
        target: &WorkSandboxTarget,
    ) -> impl std::future::Future<Output = Result<WorkSandboxInventory, ReconcileFailure>> + Send;

    fn create_workspace(
        &mut self,
        request: raw::CreateWorkspaceRequest,
    ) -> impl std::future::Future<Output = Result<(), ReconcileFailure>> + Send;

    fn create_sandbox(
        &mut self,
        request: raw::CreateSandboxRequest,
    ) -> impl std::future::Future<Output = Result<(), ReconcileFailure>> + Send;

    fn verify_runtime(
        &mut self,
        target: &WorkSandboxTarget,
    ) -> impl std::future::Future<Output = Result<VerifiedRuntime, ReconcileFailure>> + Send;
}

fn labels_match(observed: &HashMap<String, String>, expected: &HashMap<String, String>) -> bool {
    expected
        .iter()
        .all(|(key, value)| observed.get(key) == Some(value))
}

fn select_inventory<'a>(
    inventory: &'a WorkSandboxInventory,
    target: &WorkSandboxTarget,
) -> Result<(Option<&'a ObservedWorkspace>, Option<&'a ObservedSandbox>), SandboxAttentionReason> {
    if inventory.workspaces.iter().any(|workspace| {
        workspace.labels.get(WORK_ID_LABEL) == target.labels.get(WORK_ID_LABEL)
            && workspace.name != target.workspace_name
    }) {
        return Err(SandboxAttentionReason::ForeignResource);
    }
    let matching = inventory
        .workspaces
        .iter()
        .filter(|workspace| workspace.name == target.workspace_name)
        .collect::<Vec<_>>();
    if matching.len() > 1 {
        return Err(SandboxAttentionReason::DuplicateWorkspace);
    }
    let Some(workspace) = matching.first().copied() else {
        if !inventory.sandboxes.is_empty() {
            return Err(SandboxAttentionReason::InvalidGatewayResponse);
        }
        return Ok((None, None));
    };
    if workspace.id.is_empty()
        || !workspace.active
        || !labels_match(&workspace.labels, &target.labels)
    {
        return Err(SandboxAttentionReason::ForeignResource);
    }
    if inventory.sandboxes.len() > 1 {
        return Err(SandboxAttentionReason::DuplicateSandbox);
    }
    let Some(sandbox) = inventory.sandboxes.first() else {
        return Ok((Some(workspace), None));
    };
    if sandbox.id.is_empty()
        || sandbox.name != target.sandbox_name
        || sandbox.workspace != target.workspace_name
        || !labels_match(&sandbox.labels, &target.labels)
    {
        return Err(SandboxAttentionReason::ForeignResource);
    }
    if sandbox.image != target.image {
        return Err(SandboxAttentionReason::ImageMismatch);
    }
    if !sandbox_phase_is_successful(sandbox.phase)
        && matches!(
            raw::proto::SandboxPhase::try_from(sandbox.phase),
            Ok(raw::proto::SandboxPhase::Error
                | raw::proto::SandboxPhase::Deleting
                | raw::proto::SandboxPhase::Stopped)
        )
    {
        return Err(SandboxAttentionReason::SandboxTerminal);
    }
    Ok((Some(workspace), Some(sandbox)))
}

async fn attention(
    store: &WorkStore,
    claim: &SandboxReconciliationClaim,
    reason: SandboxAttentionReason,
) -> Result<ReconcileOutcome, WorkStoreError> {
    store.mark_sandbox_needs_attention(claim, reason).await?;
    Err(WorkStoreError::NeedsAttention)
}

async fn boundary_failure(
    store: &WorkStore,
    claim: &SandboxReconciliationClaim,
    failure: ReconcileFailure,
) -> Result<ReconcileOutcome, WorkStoreError> {
    match failure {
        ReconcileFailure::Retryable(reason) => Ok(ReconcileOutcome::Retryable(reason)),
        ReconcileFailure::NeedsAttention(reason) => attention(store, claim, reason).await,
    }
}

async fn authorize_external_mutation(
    store: &WorkStore,
    claim: &SandboxReconciliationClaim,
) -> Result<(), WorkStoreError> {
    match store.authorize_sandbox_reconciliation(claim).await {
        Ok(()) => Ok(()),
        Err(WorkStoreError::AuthorizationNotLive) => {
            store
                .mark_sandbox_needs_attention(claim, SandboxAttentionReason::AuthorizationNotLive)
                .await?;
            Err(WorkStoreError::AuthorizationNotLive)
        }
        Err(WorkStoreError::NeedsAttention) => {
            store
                .mark_sandbox_needs_attention(claim, SandboxAttentionReason::AuthorizationChanged)
                .await?;
            Err(WorkStoreError::NeedsAttention)
        }
        Err(error) => Err(error),
    }
}

pub async fn reconcile_once<B: WorkSandboxBoundary>(
    store: &WorkStore,
    claim: &SandboxReconciliationClaim,
    boundary: &mut B,
) -> Result<ReconcileOutcome, WorkStoreError> {
    let target = match WorkSandboxTarget::from_claim(claim) {
        Ok(target) => target,
        Err(_) => {
            return attention(store, claim, SandboxAttentionReason::AuthorizationChanged).await;
        }
    };
    let mut inventory = match boundary.inventory(&target).await {
        Ok(inventory) => inventory,
        Err(failure) => return boundary_failure(store, claim, failure).await,
    };
    let (mut workspace, mut sandbox) = match select_inventory(&inventory, &target) {
        Ok(selected) => selected,
        Err(reason) => return attention(store, claim, reason).await,
    };
    if workspace.is_none() {
        authorize_external_mutation(store, claim).await?;
        if let Err(failure) = boundary.create_workspace(target.workspace_request()).await {
            return boundary_failure(store, claim, failure).await;
        }
        inventory = match boundary.inventory(&target).await {
            Ok(inventory) => inventory,
            Err(failure) => return boundary_failure(store, claim, failure).await,
        };
        (workspace, sandbox) = match select_inventory(&inventory, &target) {
            Ok(selected) => selected,
            Err(reason) => return attention(store, claim, reason).await,
        };
        if workspace.is_none() {
            return Ok(ReconcileOutcome::Retryable(
                ReconcileRetryReason::WorkspaceNotObserved,
            ));
        }
    }
    if sandbox.is_none() {
        authorize_external_mutation(store, claim).await?;
        if let Err(failure) = boundary.create_sandbox(target.sandbox_request()).await {
            return boundary_failure(store, claim, failure).await;
        }
        inventory = match boundary.inventory(&target).await {
            Ok(inventory) => inventory,
            Err(failure) => return boundary_failure(store, claim, failure).await,
        };
        (workspace, sandbox) = match select_inventory(&inventory, &target) {
            Ok(selected) => selected,
            Err(reason) => return attention(store, claim, reason).await,
        };
        if sandbox.is_none() {
            return Ok(ReconcileOutcome::Retryable(
                ReconcileRetryReason::SandboxNotObserved,
            ));
        }
    }
    let (expected_workspace_id, expected_sandbox_id) = match (workspace, sandbox) {
        (Some(workspace), Some(sandbox)) => (workspace.id.clone(), sandbox.id.clone()),
        _ => {
            return attention(store, claim, SandboxAttentionReason::InvalidGatewayResponse).await;
        }
    };
    let verified = match boundary.verify_runtime(&target).await {
        Ok(verified) => verified,
        Err(failure) => return boundary_failure(store, claim, failure).await,
    };
    if verified.sandbox_id != expected_sandbox_id {
        return attention(store, claim, SandboxAttentionReason::RuntimeChanged).await;
    }
    let final_inventory = match boundary.inventory(&target).await {
        Ok(inventory) => inventory,
        Err(failure) => return boundary_failure(store, claim, failure).await,
    };
    let (final_workspace, final_sandbox) = match select_inventory(&final_inventory, &target) {
        Ok((Some(workspace), Some(sandbox))) => (workspace, sandbox),
        Ok(_) => return attention(store, claim, SandboxAttentionReason::RuntimeChanged).await,
        Err(reason) => return attention(store, claim, reason).await,
    };
    if final_workspace.id != expected_workspace_id || final_sandbox.id != expected_sandbox_id {
        return attention(store, claim, SandboxAttentionReason::RuntimeChanged).await;
    }
    let binding = match store
        .commit_sandbox_binding(
            claim,
            &SandboxBindingInput {
                workspace_id: final_workspace.id.clone(),
                workspace_name: final_workspace.name.clone(),
                sandbox_id: final_sandbox.id.clone(),
                sandbox_name: final_sandbox.name.clone(),
                runtime_generation: verified.runtime_generation,
                effective_policy_version: i64::from(verified.policy_version),
                effective_policy_sha256: verified.policy_hash,
                image_evidence: Some(final_sandbox.image.clone()),
            },
        )
        .await
    {
        Ok(binding) => binding,
        Err(WorkStoreError::AuthorizationNotLive) => {
            store
                .mark_sandbox_needs_attention(claim, SandboxAttentionReason::AuthorizationNotLive)
                .await?;
            return Err(WorkStoreError::AuthorizationNotLive);
        }
        Err(WorkStoreError::NeedsAttention) => {
            store
                .mark_sandbox_needs_attention(claim, SandboxAttentionReason::AuthorizationChanged)
                .await?;
            return Err(WorkStoreError::NeedsAttention);
        }
        Err(error) => return Err(error),
    };
    Ok(ReconcileOutcome::Bound(Box::new(binding)))
}

pub struct OpenShellWorkBoundary<'a> {
    client: &'a OpenShellClient,
}

impl<'a> OpenShellWorkBoundary<'a> {
    pub fn new(client: &'a OpenShellClient) -> Self {
        Self { client }
    }

    async fn raw_client(&self) -> Result<raw::AuthedGrpcClient, ReconcileFailure> {
        self.client
            .raw_grpc_fresh()
            .await
            .map_err(|_| ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable))
    }

    pub async fn verify_bound_runtime(
        &mut self,
        authorization: &BoundSandboxAuthorization,
    ) -> Result<VerifiedRuntime, RuntimeAttachError> {
        let target = WorkSandboxTarget::from_authorization(authorization)?;
        let before = self
            .inventory(&target)
            .await
            .map_err(runtime_attach_failure)?;
        verify_bound_inventory(
            &before,
            &target,
            &authorization.binding.workspace_id,
            &authorization.binding.sandbox_id,
        )?;
        let verified = verify_ready_runtime_typed(
            self.client,
            &target.sandbox_name,
            &target.workspace_name,
            &target.binding_digest,
            &target.compiled_policy,
            ExactRuntimeIdentity {
                sandbox_name: &target.sandbox_name,
                sandbox_id: &authorization.binding.sandbox_id,
                labels: &target.labels,
                image: &target.image,
            },
        )
        .await
        .map_err(|error| match error {
            LiveRuntimeError::GatewayUnavailable => RuntimeAttachError::GatewayUnavailable,
            LiveRuntimeError::NotReady => {
                RuntimeAttachError::Conflict(RuntimeConflict::RuntimePhase)
            }
            LiveRuntimeError::ObservationMismatch(_) => {
                RuntimeAttachError::Conflict(RuntimeConflict::Policy)
            }
        })?;
        if verified.sandbox_id != authorization.binding.sandbox_id
            || verified.runtime_generation != authorization.binding.runtime_generation
        {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::GatewayIdentity,
            ));
        }
        if i64::from(verified.policy_version) != authorization.binding.effective_policy_version
            || verified.policy_hash != authorization.binding.effective_policy_sha256
        {
            return Err(RuntimeAttachError::Conflict(RuntimeConflict::Policy));
        }
        let after = self
            .inventory(&target)
            .await
            .map_err(runtime_attach_failure)?;
        verify_bound_inventory(
            &after,
            &target,
            &authorization.binding.workspace_id,
            &authorization.binding.sandbox_id,
        )?;
        Ok(verified)
    }
}

fn verify_bound_inventory(
    inventory: &WorkSandboxInventory,
    target: &WorkSandboxTarget,
    workspace_id: &str,
    sandbox_id: &str,
) -> Result<(), RuntimeAttachError> {
    let (workspace, sandbox) =
        select_inventory(inventory, target).map_err(attention_to_runtime_error)?;
    let (workspace, sandbox) = match (workspace, sandbox) {
        (Some(workspace), Some(sandbox)) => (workspace, sandbox),
        _ => {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::GatewayIdentity,
            ));
        }
    };
    if sandbox.phase != raw::proto::SandboxPhase::Ready as i32 {
        return Err(RuntimeAttachError::Conflict(RuntimeConflict::RuntimePhase));
    }
    if workspace.id != workspace_id || sandbox.id != sandbox_id {
        return Err(RuntimeAttachError::Conflict(
            RuntimeConflict::GatewayIdentity,
        ));
    }
    Ok(())
}

fn attention_to_runtime_error(reason: SandboxAttentionReason) -> RuntimeAttachError {
    match reason {
        SandboxAttentionReason::ImageMismatch => {
            RuntimeAttachError::Conflict(RuntimeConflict::Image)
        }
        SandboxAttentionReason::EffectivePolicyMismatch => {
            RuntimeAttachError::Conflict(RuntimeConflict::Policy)
        }
        SandboxAttentionReason::SandboxTerminal => {
            RuntimeAttachError::Conflict(RuntimeConflict::RuntimePhase)
        }
        _ => RuntimeAttachError::Conflict(RuntimeConflict::GatewayIdentity),
    }
}

fn runtime_attach_failure(failure: ReconcileFailure) -> RuntimeAttachError {
    match failure {
        ReconcileFailure::Retryable(_) => RuntimeAttachError::GatewayUnavailable,
        ReconcileFailure::NeedsAttention(reason) => attention_to_runtime_error(reason),
    }
}

fn status_failure(status: tonic::Status) -> ReconcileFailure {
    match status.code() {
        tonic::Code::InvalidArgument | tonic::Code::Aborted | tonic::Code::FailedPrecondition => {
            ReconcileFailure::NeedsAttention(SandboxAttentionReason::ReplayConflict)
        }
        _ => ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable),
    }
}

fn runtime_failure(error: LiveRuntimeError) -> ReconcileFailure {
    match error {
        LiveRuntimeError::GatewayUnavailable => {
            ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable)
        }
        LiveRuntimeError::NotReady => {
            ReconcileFailure::Retryable(ReconcileRetryReason::SandboxNotReady)
        }
        LiveRuntimeError::ObservationMismatch(_) => {
            ReconcileFailure::NeedsAttention(SandboxAttentionReason::EffectivePolicyMismatch)
        }
    }
}

fn accept_page_token(seen: &mut HashSet<String>, current: &str) -> Result<(), ReconcileFailure> {
    if seen.insert(current.to_owned()) {
        Ok(())
    } else {
        Err(ReconcileFailure::NeedsAttention(
            SandboxAttentionReason::InvalidGatewayResponse,
        ))
    }
}

impl WorkSandboxBoundary for OpenShellWorkBoundary<'_> {
    async fn inventory(
        &mut self,
        target: &WorkSandboxTarget,
    ) -> Result<WorkSandboxInventory, ReconcileFailure> {
        let mut grpc = self.raw_client().await?;
        let mut page_token = String::new();
        let mut seen = HashSet::new();
        let mut workspaces = Vec::new();
        loop {
            accept_page_token(&mut seen, &page_token)?;
            let response = tokio::time::timeout(
                RPC_TIMEOUT,
                grpc.list_workspaces(raw::ListWorkspacesRequest {
                    page_size: PAGE_SIZE,
                    page_token,
                    label_selector: String::new(),
                }),
            )
            .await
            .map_err(|_| ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable))?
            .map_err(status_failure)?
            .into_inner();
            for workspace in response.workspaces {
                let metadata = workspace.metadata.ok_or(ReconcileFailure::NeedsAttention(
                    SandboxAttentionReason::InvalidGatewayResponse,
                ))?;
                workspaces.push(ObservedWorkspace {
                    id: metadata.id,
                    name: metadata.name,
                    labels: metadata.labels,
                    active: workspace.status.is_some_and(|status| {
                        status.phase == raw::proto::datamodel::v1::WorkspacePhase::Active as i32
                    }),
                });
            }
            if response.next_page_token.is_empty() {
                break;
            }
            page_token = response.next_page_token;
        }
        let exact_count = workspaces
            .iter()
            .filter(|workspace| workspace.name == target.workspace_name)
            .count();
        let mut sandboxes = Vec::new();
        if exact_count == 1 {
            let mut page_token = String::new();
            let mut seen = HashSet::new();
            loop {
                accept_page_token(&mut seen, &page_token)?;
                let response = tokio::time::timeout(
                    RPC_TIMEOUT,
                    grpc.list_sandboxes(raw::ListSandboxesRequest {
                        workspace_scope: Some(raw::proto::workspace_selector(
                            &target.workspace_name,
                        )),
                        page_size: PAGE_SIZE,
                        page_token,
                        label_selector: String::new(),
                        parent: String::new(),
                    }),
                )
                .await
                .map_err(|_| ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable))?
                .map_err(status_failure)?
                .into_inner();
                for sandbox in response.sandboxes {
                    let metadata = sandbox.metadata.ok_or(ReconcileFailure::NeedsAttention(
                        SandboxAttentionReason::InvalidGatewayResponse,
                    ))?;
                    let image = sandbox
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.template.as_ref())
                        .map(|template| template.image.clone())
                        .ok_or(ReconcileFailure::NeedsAttention(
                            SandboxAttentionReason::InvalidGatewayResponse,
                        ))?;
                    let phase = sandbox.status.as_ref().map_or(0, |status| status.phase);
                    sandboxes.push(ObservedSandbox {
                        id: metadata.id,
                        name: metadata.name,
                        workspace: metadata.workspace,
                        labels: metadata.labels,
                        image,
                        phase,
                    });
                }
                if response.next_page_token.is_empty() {
                    break;
                }
                page_token = response.next_page_token;
            }
        }
        Ok(WorkSandboxInventory {
            workspaces,
            sandboxes,
        })
    }

    async fn create_workspace(
        &mut self,
        request: raw::CreateWorkspaceRequest,
    ) -> Result<(), ReconcileFailure> {
        let mut grpc = self.raw_client().await?;
        tokio::time::timeout(RPC_TIMEOUT, grpc.create_workspace(request))
            .await
            .map_err(|_| ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable))?
            .map_err(status_failure)?;
        Ok(())
    }

    async fn create_sandbox(
        &mut self,
        request: raw::CreateSandboxRequest,
    ) -> Result<(), ReconcileFailure> {
        let mut grpc = self.raw_client().await?;
        tokio::time::timeout(RPC_TIMEOUT, grpc.create_sandbox(request))
            .await
            .map_err(|_| ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable))?
            .map_err(status_failure)?;
        Ok(())
    }

    async fn verify_runtime(
        &mut self,
        target: &WorkSandboxTarget,
    ) -> Result<VerifiedRuntime, ReconcileFailure> {
        verify_live_runtime_typed(
            self.client,
            &target.sandbox_name,
            &target.workspace_name,
            &target.binding_digest,
            &target.compiled_policy,
        )
        .await
        .map_err(runtime_failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_store::{ExecutionIntent, PinnedSandboxImage, WorkId};
    use raw::proto::SandboxPhase;
    use sha2::{Digest, Sha256};
    use std::str::FromStr;

    #[test]
    fn gateway_rpc_failures_remain_typed_retryable_reconciliation_failures() {
        for status in [
            tonic::Status::deadline_exceeded("Deadline expired before operation could complete"),
            tonic::Status::unauthenticated(
                "request does not have valid authentication credentials",
            ),
        ] {
            assert_eq!(
                runtime_failure(LiveRuntimeError::from_status(status)),
                ReconcileFailure::Retryable(ReconcileRetryReason::GatewayUnavailable)
            );
        }
        assert_eq!(
            runtime_failure(LiveRuntimeError::ObservationMismatch(
                "effective policy mismatch".into(),
            )),
            ReconcileFailure::NeedsAttention(SandboxAttentionReason::EffectivePolicyMismatch)
        );
    }

    fn claim() -> SandboxReconciliationClaim {
        let roe_document = br#"{"engagement_name":"work-00000000-0000-4000-8000-000000000071","machine_enforcement":{"in_scope":["example.test"],"out_of_scope":[],"authorized_windows":[["2026-12-20T00:00:00Z","2026-12-22T00:00:00Z"]],"blackout_windows":[]}}"#.to_vec();
        let machine = serde_json::from_slice::<Value>(&roe_document).unwrap();
        let compiled = compile_openshell_policy(
            &machine["machine_enforcement"],
            &PolicyOptions::from_values(&HashMap::new()).unwrap(),
        );
        SandboxReconciliationClaim {
            intent: ExecutionIntent {
                id: "intent-00000000-0000-4000-8000-000000000072".into(),
                work_id: WorkId::from_str("work-00000000-0000-4000-8000-000000000071").unwrap(),
                client_request_id: "request".into(),
                owner_nonce: "00000000-0000-4000-8000-000000000073".into(),
                candidate_id: "00000000-0000-4000-8000-000000000074".into(),
                candidate_version: 1,
                turn_id: "00000000-0000-4000-8000-000000000075".into(),
                turn_sequence: 1,
                operator_action_id: "00000000-0000-4000-8000-000000000076".into(),
                roe_sha256: format!("{:x}", Sha256::digest(&roe_document)),
                policy_sha256: compiled.canonical_hash,
                sandbox_image: PinnedSandboxImage::parse("ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap(),
                created_at: "2026-12-21T00:00:00Z".into(),
            },
            attempt_id: "00000000-0000-4000-8000-000000000077".into(),
            canonical_workspace: std::env::temp_dir().join("decepticon-unit3"),
            roe_document,
        }
    }

    #[test]
    fn names_labels_and_raw_requests_are_bound_to_the_same_attempt() {
        let claim = claim();
        let target = WorkSandboxTarget::from_claim(&claim).unwrap();
        assert_eq!(target.workspace_name.len(), 19);
        assert_eq!(target.sandbox_name.len(), 19);
        assert_eq!(&target.workspace_name[..3], "dw-");
        assert_eq!(&target.sandbox_name[..3], "ds-");
        assert_eq!(target.labels[BINDING_LABEL].len(), 52);
        assert_eq!(target.labels[WORK_ID_LABEL], claim.intent.work_id.as_str());
        assert_eq!(target.labels[OWNER_NONCE_LABEL], claim.intent.owner_nonce);
        assert_eq!(target.labels[INTENT_ID_LABEL], claim.intent.id);
        let workspace = target.workspace_request();
        let sandbox = target.sandbox_request();
        assert_eq!(workspace.request_id, claim.attempt_id);
        assert_eq!(sandbox.request_id, claim.attempt_id);
        assert_eq!(workspace.labels, sandbox.labels);
        assert_eq!(
            sandbox.spec.unwrap().template.unwrap().image,
            claim.intent.sandbox_image.as_str()
        );
    }

    #[test]
    fn complete_inventory_rejects_foreign_and_duplicate_state() {
        let target = WorkSandboxTarget::from_claim(&claim()).unwrap();
        let workspace = ObservedWorkspace {
            id: "workspace-id".into(),
            name: target.workspace_name.clone(),
            labels: target.labels.clone(),
            active: true,
        };
        let sandbox = ObservedSandbox {
            id: "sandbox-id".into(),
            name: target.sandbox_name.clone(),
            workspace: target.workspace_name.clone(),
            labels: target.labels.clone(),
            image: target.image.clone(),
            phase: SandboxPhase::Ready as i32,
        };
        assert!(
            select_inventory(
                &WorkSandboxInventory {
                    workspaces: vec![workspace.clone()],
                    sandboxes: vec![sandbox.clone()],
                },
                &target
            )
            .is_ok()
        );
        assert_eq!(
            select_inventory(
                &WorkSandboxInventory {
                    workspaces: vec![workspace.clone(), workspace],
                    sandboxes: vec![],
                },
                &target
            ),
            Err(SandboxAttentionReason::DuplicateWorkspace)
        );
        assert_eq!(
            select_inventory(
                &WorkSandboxInventory {
                    workspaces: vec![ObservedWorkspace {
                        id: "workspace-id".into(),
                        name: target.workspace_name.clone(),
                        labels: target.labels.clone(),
                        active: true,
                    }],
                    sandboxes: vec![sandbox.clone(), sandbox],
                },
                &target
            ),
            Err(SandboxAttentionReason::DuplicateSandbox)
        );
    }

    #[test]
    fn bound_observation_rejects_inventory_drift_after_detailed_read() {
        let target = WorkSandboxTarget::from_claim(&claim()).unwrap();
        let inventory = WorkSandboxInventory {
            workspaces: vec![ObservedWorkspace {
                id: "workspace-id".into(),
                name: target.workspace_name.clone(),
                labels: target.labels.clone(),
                active: true,
            }],
            sandboxes: vec![ObservedSandbox {
                id: "sandbox-id".into(),
                name: target.sandbox_name.clone(),
                workspace: target.workspace_name.clone(),
                labels: target.labels.clone(),
                image: target.image.clone(),
                phase: SandboxPhase::Ready as i32,
            }],
        };
        assert_eq!(
            verify_bound_inventory(&inventory, &target, "workspace-id", "sandbox-id"),
            Ok(())
        );

        let mut changed_workspace_id = inventory.clone();
        changed_workspace_id.workspaces[0].id = "other-workspace".into();
        assert!(
            verify_bound_inventory(&changed_workspace_id, &target, "workspace-id", "sandbox-id")
                .is_err()
        );
        let mut changed_workspace_label = inventory.clone();
        changed_workspace_label.workspaces[0]
            .labels
            .insert(WORK_ID_LABEL.into(), "other-work".into());
        assert!(
            verify_bound_inventory(
                &changed_workspace_label,
                &target,
                "workspace-id",
                "sandbox-id"
            )
            .is_err()
        );
        let mut changed_sandbox_label = inventory.clone();
        changed_sandbox_label.sandboxes[0]
            .labels
            .insert(INTENT_ID_LABEL.into(), "other-intent".into());
        assert!(
            verify_bound_inventory(
                &changed_sandbox_label,
                &target,
                "workspace-id",
                "sandbox-id"
            )
            .is_err()
        );
        let mut changed_image = inventory;
        changed_image.sandboxes[0].image = "other@sha256:digest".into();
        assert!(
            verify_bound_inventory(&changed_image, &target, "workspace-id", "sandbox-id").is_err()
        );
    }

    #[test]
    fn pagination_accepts_distinct_pages_and_rejects_a_repeated_token() {
        let mut seen = HashSet::new();
        assert!(accept_page_token(&mut seen, "").is_ok());
        assert!(accept_page_token(&mut seen, "page-2").is_ok());
        assert_eq!(
            accept_page_token(&mut seen, "page-2"),
            Err(ReconcileFailure::NeedsAttention(
                SandboxAttentionReason::InvalidGatewayResponse
            ))
        );
    }
}
