use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use quantum_agent_checkpoint::{
    base::{
        BaseCheckpointSaver, Checkpoint, CheckpointConfig, CheckpointTuple, PruneStrategy, Saver,
        checkpoint_metadata,
    },
    indexmap::IndexMap,
    serde::Typed,
    value::{BoxFut, Error as SaverError},
};
use quantum_agent_checkpoint_sqlite::SqliteSaver;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tokio::sync::Notify;

use super::{
    AttemptClaim, ClaimDecision, ClaimOperation, DispatchedAttempt, DurableGraphOutcome,
    PendingQuantumDispatch, ProcessInstanceId, QuantumAttempt, QuantumAttemptOperation,
    QuantumCheckpointReceipt, QuantumDispatchResolution, QuantumRun, QuantumRunError, QuantumRunId,
    QuantumRunState, Result, RunRequestId, Sha256Digest, WorkStore, WorkStoreError, quantum_run,
    server_lease,
};

const MAX_NAMESPACE_BYTES: usize = 512;
const MAX_ID_BYTES: usize = 512;
const MAX_TASK_PATH_BYTES: usize = 4096;
const MAX_STRUCTURED_BYTES: usize = 64 * 1024;
const MAX_TYPED_VALUE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_VALUE_BYTES: usize = 64 * 1024 * 1024;
const MAX_WRITES: usize = 4096;
const MAX_OUTPUTS: usize = 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;

/// The exact composite Quantum frontier selected after the graph saver flushes.
pub struct QuantumCheckpointSelection {
    addressed: RawAddress,
    frontier: BTreeMap<String, String>,
    #[cfg(test)]
    test_barrier: Option<AttestationTestBarrier>,
}

#[cfg(test)]
#[derive(Debug)]
pub(super) enum AttestationTestBarrier {
    AfterReceiptInsert,
    BeforeFinalCommit {
        entered: std::sync::mpsc::Sender<()>,
        release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    },
}

impl QuantumCheckpointSelection {
    pub fn new(
        addressed_namespace: &str,
        addressed_checkpoint_id: &str,
        frontier: BTreeMap<String, String>,
    ) -> Result<Self> {
        let addressed = RawAddress::new(addressed_namespace, addressed_checkpoint_id)
            .map_err(|_| WorkStoreError::InvalidInput("invalid quantum checkpoint selection"))?;
        if frontier.is_empty()
            || frontier.len() > MAX_OUTPUTS
            || frontier.get(addressed_namespace).map(String::as_str)
                != Some(addressed_checkpoint_id)
            || frontier.iter().any(|(namespace, checkpoint_id)| {
                RawAddress::new(namespace, checkpoint_id).is_err()
            })
        {
            return Err(WorkStoreError::InvalidInput(
                "invalid quantum checkpoint selection",
            ));
        }
        Ok(Self {
            addressed,
            frontier,
            #[cfg(test)]
            test_barrier: None,
        })
    }

    #[cfg(test)]
    pub(super) fn block_final_commit_for_test(
        &mut self,
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        self.test_barrier = Some(AttestationTestBarrier::BeforeFinalCommit {
            entered,
            release: Arc::new(std::sync::Mutex::new(release)),
        });
    }

    #[cfg(test)]
    pub(super) fn fail_after_receipt_insert_for_test(&mut self) {
        self.test_barrier = Some(AttestationTestBarrier::AfterReceiptInsert);
    }
}

/// A receipt whose raw composite bytes and immutable manifest committed together.
pub struct AttestedQuantumCheckpoint {
    receipt: QuantumCheckpointReceipt,
    raw_checkpoint_namespace: String,
    manifest_sha256: Sha256Digest,
}

/// The unique attempt authority returned after checkpoint attestation is durable.
pub struct AttestedQuantumAttempt {
    dispatch: DispatchedAttempt,
    checkpoint: AttestedQuantumCheckpoint,
}

impl AttestedQuantumAttempt {
    pub fn into_parts(self) -> (DispatchedAttempt, AttestedQuantumCheckpoint) {
        (self.dispatch, self.checkpoint)
    }
}

/// Caller-owned authority for an attestation whose commit may be unacknowledged.
pub struct PendingQuantumAttestation {
    dispatch: Option<DispatchedAttempt>,
    state: PendingAttestationState,
}

enum PendingAttestationState {
    Closing(ClosingAttestation),
    Prepared(PreparedAttestation),
    Confirmed(AttestedQuantumCheckpoint),
    Exhausted,
}

struct ClosingAttestation {
    active: ActiveQuantumSaver,
    quiescent_outputs: Option<BTreeMap<String, RawAddress>>,
    selection: Option<QuantumCheckpointSelection>,
    observed_event_sequence: u64,
}

struct PreparedAttestation {
    home: PathBuf,
    run_id: String,
    run: QuantumRun,
    operation: QuantumAttemptOperation,
    selection: QuantumCheckpointSelection,
    observed_event_sequence: u64,
    attempt_ordinal: i64,
    predecessor: Option<(String, String)>,
    entries: Vec<ManifestEntry>,
    checkpoint_bytes_total: usize,
    metadata_bytes_total: usize,
    writes_bytes_total: usize,
    receipt_namespace: String,
    checkpoint_map_json: String,
    checkpoint_config_sha256: Sha256Digest,
    metadata_sha256: Sha256Digest,
    manifest_sha256: Sha256Digest,
    attached_at: String,
    final_commit_started: bool,
}

impl PendingQuantumAttestation {
    pub fn begin(
        active: ActiveQuantumSaver,
        dispatch: DispatchedAttempt,
        selection: QuantumCheckpointSelection,
        observed_event_sequence: u64,
    ) -> Self {
        let mut active = active;
        active.begin_attestation_close();
        Self {
            dispatch: Some(dispatch),
            state: PendingAttestationState::Closing(ClosingAttestation {
                active,
                quiescent_outputs: None,
                selection: Some(selection),
                observed_event_sequence,
            }),
        }
    }

    pub(super) fn begin_quiescent(
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
    ) -> std::result::Result<Self, QuantumRunError> {
        let (active, current_outputs) = saver.into_parts();
        let addressed = current_outputs
            .get("")
            .cloned()
            .ok_or(QuantumRunError::CheckpointConflict)?;
        let frontier = current_outputs
            .iter()
            .map(|(namespace, address)| (namespace.clone(), address.checkpoint_id.clone()))
            .collect();
        Ok(Self {
            dispatch: Some(dispatch),
            state: PendingAttestationState::Closing(ClosingAttestation {
                active,
                quiescent_outputs: Some(current_outputs),
                selection: Some(QuantumCheckpointSelection {
                    addressed,
                    frontier,
                    #[cfg(test)]
                    test_barrier: None,
                }),
                observed_event_sequence,
            }),
        })
    }

    pub fn finish(&mut self) -> std::result::Result<AttestedQuantumAttempt, QuantumRunError> {
        let state = std::mem::replace(&mut self.state, PendingAttestationState::Exhausted);
        let PendingAttestationState::Confirmed(checkpoint) = state else {
            self.state = state;
            return Err(QuantumRunError::StaleCapability);
        };
        let dispatch = self
            .dispatch
            .take()
            .ok_or(QuantumRunError::StaleCapability)?;
        Ok(AttestedQuantumAttempt {
            dispatch,
            checkpoint,
        })
    }

    pub fn abort(&mut self) -> std::result::Result<DispatchedAttempt, QuantumRunError> {
        let can_abort = matches!(self.state, PendingAttestationState::Closing(_))
            || matches!(
                self.state,
                PendingAttestationState::Prepared(PreparedAttestation {
                    final_commit_started: false,
                    ..
                })
            );
        if !can_abort {
            return Err(QuantumRunError::StaleCapability);
        }
        self.state = PendingAttestationState::Exhausted;
        self.dispatch.take().ok_or(QuantumRunError::StaleCapability)
    }
}

pub(crate) struct PendingQuantumInvocationSeal {
    state: PendingInvocationSealState,
}

enum PendingInvocationSealState {
    Prepared {
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
        expected_outcome: DurableGraphOutcome,
    },
    Attesting(PendingQuantumAttestation),
    Confirmed(SealedQuantumInvocation),
    Exhausted,
}

pub(crate) enum SealedQuantumInvocation {
    Checkpointed(Box<AttestedQuantumAttempt>),
    NoCheckpoint(DispatchedAttempt),
}

impl PendingQuantumInvocationSeal {
    pub(crate) fn begin(
        saver: QuiescentQuantumSaver,
        dispatch: DispatchedAttempt,
        observed_event_sequence: u64,
        expected_outcome: DurableGraphOutcome,
    ) -> std::result::Result<Self, QuantumRunError> {
        if observed_event_sequence == 0 || observed_event_sequence > 4094 {
            return Err(QuantumRunError::CheckpointConflict);
        }
        Ok(Self {
            state: PendingInvocationSealState::Prepared {
                saver,
                dispatch,
                observed_event_sequence,
                expected_outcome,
            },
        })
    }

    pub(crate) fn finish(
        &mut self,
    ) -> std::result::Result<SealedQuantumInvocation, QuantumRunError> {
        match std::mem::replace(&mut self.state, PendingInvocationSealState::Exhausted) {
            PendingInvocationSealState::Confirmed(sealed) => Ok(sealed),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }
}

impl PreparedAttestation {
    fn predecessor(&self) -> Option<(&str, &str)> {
        self.predecessor
            .as_ref()
            .map(|(namespace, checkpoint_id)| (namespace.as_str(), checkpoint_id.as_str()))
    }

    fn checkpoint(
        &self,
        dispatch: &DispatchedAttempt,
        attached_at: String,
    ) -> AttestedQuantumCheckpoint {
        AttestedQuantumCheckpoint {
            receipt: QuantumCheckpointReceipt {
                run_id: self.run.id.clone(),
                checkpoint_namespace: self.receipt_namespace.clone(),
                checkpoint_id: self.selection.addressed.checkpoint_id.clone(),
                attempt_id: dispatch.attempt_id().clone(),
                parent: self.predecessor.clone(),
                saver_kind: "quantum_sqlite_v1".into(),
                checkpoint_map_json: self.checkpoint_map_json.clone(),
                checkpoint_config_sha256: self.checkpoint_config_sha256.clone(),
                metadata_sha256: self.metadata_sha256.clone(),
                observed_event_sequence: self.observed_event_sequence,
                attached_at,
            },
            raw_checkpoint_namespace: self.selection.addressed.namespace.clone(),
            manifest_sha256: self.manifest_sha256.clone(),
        }
    }
}

impl AttestedQuantumCheckpoint {
    pub fn receipt(&self) -> &QuantumCheckpointReceipt {
        &self.receipt
    }

    pub fn raw_checkpoint_namespace(&self) -> &str {
        &self.raw_checkpoint_namespace
    }

    pub fn manifest_sha256(&self) -> &Sha256Digest {
        &self.manifest_sha256
    }
}

/// Exact manifest bytes verified while the selected run is still paused.
pub struct VerifiedResumeCheckpoint {
    prepared: PreparedQuantumSaver,
    receipt: QuantumCheckpointReceipt,
    selected: BTreeSet<RawAddress>,
    dependencies: BTreeSet<RawAddress>,
}

pub struct VerifiedResumeAttemptClaim {
    claim: AttemptClaim,
    verified: VerifiedResumeCheckpoint,
    #[cfg(test)]
    fail_activation_after_dispatch: bool,
}

pub struct PendingVerifiedResumeDispatch {
    dispatch: PendingQuantumDispatch,
    verified: Option<VerifiedResumeCheckpoint>,
    committed: Option<DispatchedAttempt>,
    #[cfg(test)]
    fail_activation_after_dispatch: bool,
}

pub enum VerifiedResumeDispatchResolution {
    Claimed(Box<VerifiedResumeAttemptClaim>),
    Dispatched(Box<(DispatchedAttempt, ActiveQuantumSaver)>),
    Closed(Box<QuantumRun>),
}

impl PendingVerifiedResumeDispatch {
    async fn activate(
        &mut self,
    ) -> std::result::Result<(DispatchedAttempt, ActiveQuantumSaver), QuantumRunError> {
        #[cfg(test)]
        if self.fail_activation_after_dispatch {
            self.fail_activation_after_dispatch = false;
            return Err(QuantumRunError::StaleCapability);
        }
        let dispatch = self
            .committed
            .as_mut()
            .ok_or(QuantumRunError::StaleCapability)?;
        let active =
            VerifiedResumeCheckpoint::activate_retained(&mut self.verified, dispatch).await?;
        let dispatch = self
            .committed
            .take()
            .expect("validated pending Resume dispatch");
        Ok((dispatch, active))
    }
}

#[cfg(test)]
impl VerifiedResumeAttemptClaim {
    pub(super) fn fail_activation_after_dispatch_for_test(&mut self) {
        self.fail_activation_after_dispatch = true;
    }
}

impl VerifiedResumeAttemptClaim {
    pub fn into_pending_dispatch(self: Box<Self>) -> PendingVerifiedResumeDispatch {
        let claim = *self;
        PendingVerifiedResumeDispatch {
            dispatch: claim.claim.into_pending_dispatch(),
            verified: Some(claim.verified),
            committed: None,
            #[cfg(test)]
            fail_activation_after_dispatch: claim.fail_activation_after_dispatch,
        }
    }
}

pub enum VerifiedResumeClaimDecision {
    Claimed(Box<VerifiedResumeAttemptClaim>),
    Replay(QuantumAttempt),
    Closed(QuantumRun),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PreDispatchFailure {
    RuntimeAuthorization,
    GraphResolution,
}

impl PreDispatchFailure {
    fn as_str(self) -> &'static str {
        match self {
            Self::RuntimeAuthorization => "runtime_revalidation_failed",
            Self::GraphResolution => "graph_resolution_failed",
        }
    }
}

pub(crate) enum PreparedInvocationClaim {
    Fresh {
        claim: AttemptClaim,
        saver: Box<PreparedQuantumSaver>,
    },
    Resume(Box<VerifiedResumeAttemptClaim>),
}

pub(crate) struct PendingInvocationDispatch {
    state: PendingInvocationDispatchState,
    rejection: Option<PreDispatchFailure>,
}

enum PendingInvocationDispatchState {
    FreshClaimed {
        dispatch: PendingQuantumDispatch,
        saver: Option<PreparedQuantumSaver>,
    },
    FreshDispatched {
        dispatch: Option<DispatchedAttempt>,
        saver: Option<PreparedQuantumSaver>,
    },
    Resume(Box<PendingVerifiedResumeDispatch>),
    Resolved(InvocationDispatchResolution),
    Exhausted,
}

pub(crate) enum InvocationDispatchResolution {
    Claimed(PreparedInvocationClaim),
    Dispatched {
        dispatch: DispatchedAttempt,
        saver: Box<ActiveQuantumSaver>,
    },
    Closed,
}

impl PreparedInvocationClaim {
    pub(crate) fn into_pending_dispatch(self) -> PendingInvocationDispatch {
        let state = match self {
            Self::Fresh { claim, saver } => PendingInvocationDispatchState::FreshClaimed {
                dispatch: claim.into_pending_dispatch(),
                saver: Some(*saver),
            },
            Self::Resume(claim) => {
                PendingInvocationDispatchState::Resume(Box::new(claim.into_pending_dispatch()))
            }
        };
        PendingInvocationDispatch {
            state,
            rejection: None,
        }
    }
}

impl PendingInvocationDispatch {
    pub(crate) fn finish(
        &mut self,
    ) -> std::result::Result<InvocationDispatchResolution, QuantumRunError> {
        match std::mem::replace(&mut self.state, PendingInvocationDispatchState::Exhausted) {
            PendingInvocationDispatchState::Resolved(resolution) => Ok(resolution),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }
}

impl VerifiedResumeCheckpoint {
    pub(super) fn receipt(&self) -> &QuantumCheckpointReceipt {
        &self.receipt
    }

    async fn activate_retained(
        verified: &mut Option<Self>,
        dispatch: &mut DispatchedAttempt,
    ) -> std::result::Result<ActiveQuantumSaver, QuantumRunError> {
        let verification = verified.as_ref().ok_or(QuantumRunError::StaleCapability)?;
        let operation = verification
            .prepared
            .validate_activation(dispatch, true)
            .await?;
        dispatch.consume_saver_activation()?;
        let verification = verified.take().ok_or(QuantumRunError::StaleCapability)?;
        Ok(verification.prepared.build_active(
            operation,
            dispatch,
            verification.selected,
            verification.dependencies,
            Some(verification.receipt),
        ))
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct RawAddress {
    pub(super) namespace: String,
    pub(super) checkpoint_id: String,
}

impl RawAddress {
    fn new(namespace: &str, checkpoint_id: &str) -> std::result::Result<Self, SaverError> {
        validate_component(namespace, MAX_NAMESPACE_BYTES, true, "checkpoint namespace")?;
        validate_component(checkpoint_id, MAX_ID_BYTES, false, "checkpoint ID")?;
        Ok(Self {
            namespace: namespace.to_owned(),
            checkpoint_id: checkpoint_id.to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputState {
    ProvisionalWrites,
    PendingPut,
    Committed,
    Poisoned,
}

struct ScopeState {
    phase: Phase,
    in_flight: usize,
    mutation_poisoned: bool,
    outputs: BTreeMap<RawAddress, OutputState>,
    latest_outputs: BTreeMap<String, RawAddress>,
}

impl Default for ScopeState {
    fn default() -> Self {
        Self {
            phase: Phase::Open,
            in_flight: 0,
            mutation_poisoned: false,
            outputs: BTreeMap::new(),
            latest_outputs: BTreeMap::new(),
        }
    }
}

pub(super) struct ProxyCore {
    raw: Saver,
    pub(super) thread_id: String,
    pub(super) run_id: String,
    pub(super) attempt_id: String,
    pub(super) graph_id: String,
    pub(super) graph_revision_sha256: String,
    selected: BTreeSet<RawAddress>,
    dependencies: BTreeSet<RawAddress>,
    state: Mutex<ScopeState>,
    changed: Notify,
}

struct ScopedSaverProxy {
    core: Arc<ProxyCore>,
}

/// A protected official saver bound to one exact run revision, but not yet runnable.
pub struct PreparedQuantumSaver {
    store: WorkStore,
    run: QuantumRun,
    raw: Saver,
    #[cfg(windows)]
    _path_guards: Vec<fs::File>,
}

struct OfficialQuantumSaver {
    raw: Saver,
    #[cfg(windows)]
    _path_guards: Vec<fs::File>,
}

/// The only runnable saver capability. It is deliberately not cloneable.
pub struct ActiveQuantumSaver {
    store: WorkStore,
    run: QuantumRun,
    operation: QuantumAttemptOperation,
    saver: Option<Saver>,
    #[cfg(test)]
    proxy: Arc<ScopedSaverProxy>,
    core: Arc<ProxyCore>,
    predecessor: Option<QuantumCheckpointReceipt>,
    #[cfg(windows)]
    _path_guards: Vec<fs::File>,
}

pub(crate) struct QuiescentQuantumSaver {
    active: ActiveQuantumSaver,
    current_outputs: BTreeMap<String, RawAddress>,
}

pub(crate) struct QuantumSaverInvocation {
    pub graph: std::result::Result<(), quantum_agent_harness::prelude::Fail>,
    pub saver: std::result::Result<QuiescentQuantumSaver, WorkStoreError>,
}

impl QuiescentQuantumSaver {
    #[cfg(test)]
    pub(super) fn current_outputs(&self) -> &BTreeMap<String, RawAddress> {
        &self.current_outputs
    }

    fn into_parts(self) -> (ActiveQuantumSaver, BTreeMap<String, RawAddress>) {
        (self.active, self.current_outputs)
    }
}

impl PreparedQuantumSaver {
    pub async fn verify_resume_checkpoint(
        self,
        receipt: &QuantumCheckpointReceipt,
    ) -> std::result::Result<VerifiedResumeCheckpoint, QuantumRunError> {
        if self.run.state != QuantumRunState::Paused
            || receipt.run_id != self.run.id
            || receipt.saver_kind != "quantum_sqlite_v1"
            || self.run.resume_checkpoint.as_ref()
                != Some(&(
                    receipt.checkpoint_namespace.clone(),
                    receipt.checkpoint_id.clone(),
                ))
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let mut transaction = self.store.pool.begin().await?;
        let run = quantum_run::load_run(&mut transaction, &self.run.id).await?;
        if run != self.run {
            return Err(QuantumRunError::StaleRevision);
        }
        let stored = quantum_run::load_checkpoint(
            &mut transaction,
            &run.id,
            &receipt.checkpoint_namespace,
            &receipt.checkpoint_id,
        )
        .await?;
        if stored != *receipt {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let config: Value = serde_json::from_str(&receipt.checkpoint_map_json)
            .map_err(|_| QuantumRunError::CheckpointConflict)?;
        let raw_namespace = config
            .pointer("/decepticon/raw_checkpoint_namespace")
            .and_then(Value::as_str)
            .ok_or(QuantumRunError::CheckpointConflict)?;
        let frontier_object = config
            .pointer("/decepticon/checkpoint_map")
            .and_then(Value::as_object)
            .ok_or(QuantumRunError::CheckpointConflict)?;
        let frontier = frontier_object
            .iter()
            .map(|(namespace, checkpoint_id)| {
                checkpoint_id
                    .as_str()
                    .map(|checkpoint_id| (namespace.clone(), checkpoint_id.to_owned()))
                    .ok_or(QuantumRunError::CheckpointConflict)
            })
            .collect::<std::result::Result<BTreeMap<_, _>, _>>()?;
        let selection = QuantumCheckpointSelection::new(
            raw_namespace,
            &receipt.checkpoint_id,
            frontier.clone(),
        )
        .map_err(QuantumRunError::Store)?;
        if receipt.checkpoint_namespace != receipt_namespace_key(raw_namespace)
            || config
                .pointer("/configurable/thread_id")
                .and_then(Value::as_str)
                != Some(run.checkpoint_thread_id.as_str())
            || config
                .pointer("/configurable/checkpoint_ns")
                .and_then(Value::as_str)
                != Some(receipt.checkpoint_namespace.as_str())
            || config
                .pointer("/configurable/checkpoint_id")
                .and_then(Value::as_str)
                != Some(receipt.checkpoint_id.as_str())
            || quantum_run::checkpoint_config_digest(
                &run,
                &receipt.checkpoint_namespace,
                &receipt.checkpoint_id,
                &receipt.checkpoint_map_json,
            ) != receipt.checkpoint_config_sha256
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let header = sqlx::query(
            "SELECT attempt_id, observed_event_sequence, thread_id, raw_checkpoint_namespace, \
             raw_checkpoint_id, parent_checkpoint_namespace, parent_checkpoint_id, \
             attempt_ordinal, graph_id, graph_revision_sha256, checkpoint_config_sha256, \
             metadata_sha256, entry_count, manifest_sha256, checkpoint_bytes_total, \
             metadata_bytes_total, writes_bytes_total, saver_format_version \
             FROM quantum_saver_manifests \
             WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
        )
        .bind(run.id.to_string())
        .bind(&receipt.checkpoint_namespace)
        .bind(&receipt.checkpoint_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(QuantumRunError::CheckpointConflict)?;
        let entry_rows = sqlx::query(
            "SELECT ordinal, role, raw_checkpoint_namespace, raw_checkpoint_id, \
             parent_checkpoint_id, checkpoint_type, checkpoint_sha256, checkpoint_bytes, \
             metadata_sha256, metadata_bytes, writes_sha256, writes_count, writes_bytes \
             FROM quantum_saver_manifest_entries \
             WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ? \
             ORDER BY ordinal",
        )
        .bind(run.id.to_string())
        .bind(&receipt.checkpoint_namespace)
        .bind(&receipt.checkpoint_id)
        .fetch_all(&mut *transaction)
        .await?;
        if entry_rows.is_empty() || entry_rows.len() > MAX_OUTPUTS {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let mut selected = BTreeSet::new();
        let mut dependencies = BTreeSet::new();
        let mut entries = Vec::with_capacity(entry_rows.len());
        for (ordinal, row) in entry_rows.iter().enumerate() {
            if row.try_get::<i64, _>("ordinal")?
                != i64::try_from(ordinal).map_err(|_| QuantumRunError::CheckpointConflict)?
            {
                return Err(QuantumRunError::CheckpointConflict);
            }
            let address = RawAddress::new(
                &row.try_get::<String, _>("raw_checkpoint_namespace")?,
                &row.try_get::<String, _>("raw_checkpoint_id")?,
            )
            .map_err(|_| QuantumRunError::CheckpointConflict)?;
            let role = match row.try_get::<String, _>("role")?.as_str() {
                "selected" => ManifestRole::Selected,
                "dependency" => ManifestRole::Dependency,
                _ => return Err(QuantumRunError::CheckpointConflict),
            };
            let mut recomputed =
                read_manifest_entry(&mut transaction, &run.checkpoint_thread_id, &address).await?;
            recomputed.role = role;
            let owner_attempt = reserved_metadata_attempt(
                &recomputed,
                &run.id.to_string(),
                run.graph.graph_id(),
                run.graph.revision_sha256().as_str(),
            )?;
            let owner_exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM quantum_run_attempts WHERE run_id = ? AND id = ?",
            )
            .bind(run.id.to_string())
            .bind(owner_attempt)
            .fetch_one(&mut *transaction)
            .await?;
            if owner_exists != 1 {
                return Err(QuantumRunError::CheckpointConflict);
            }
            if row.try_get::<Option<String>, _>("parent_checkpoint_id")?
                != recomputed.parent_checkpoint_id
                || row.try_get::<String, _>("checkpoint_type")? != recomputed.checkpoint_type
                || row.try_get::<String, _>("checkpoint_sha256")?
                    != hex_digest(&recomputed.checkpoint)
                || row.try_get::<i64, _>("checkpoint_bytes")?
                    != i64::try_from(recomputed.checkpoint.len())
                        .map_err(|_| QuantumRunError::CheckpointConflict)?
                || row.try_get::<String, _>("metadata_sha256")? != hex_digest(&recomputed.metadata)
                || row.try_get::<i64, _>("metadata_bytes")?
                    != i64::try_from(recomputed.metadata.len())
                        .map_err(|_| QuantumRunError::CheckpointConflict)?
                || row.try_get::<String, _>("writes_sha256")? != recomputed.writes_sha256.as_str()
                || row.try_get::<i64, _>("writes_count")?
                    != i64::try_from(recomputed.writes_count)
                        .map_err(|_| QuantumRunError::CheckpointConflict)?
                || row.try_get::<i64, _>("writes_bytes")?
                    != i64::try_from(recomputed.writes_bytes)
                        .map_err(|_| QuantumRunError::CheckpointConflict)?
            {
                return Err(QuantumRunError::CheckpointConflict);
            }
            match role {
                ManifestRole::Selected => {
                    selected.insert(address);
                }
                ManifestRole::Dependency => {
                    dependencies.insert(address);
                }
            }
            entries.push(recomputed);
        }
        let expected_selected = frontier
            .into_iter()
            .map(|(namespace, checkpoint_id)| RawAddress {
                namespace,
                checkpoint_id,
            })
            .collect::<BTreeSet<_>>();
        if selected != expected_selected
            || !selected.contains(&selection.addressed)
            || !selected.is_disjoint(&dependencies)
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let checkpoint_bytes_total =
            checked_total(entries.iter().map(|entry| entry.checkpoint.len()))?;
        let metadata_bytes_total = checked_total(entries.iter().map(|entry| entry.metadata.len()))?;
        let writes_bytes_total = checked_total(entries.iter().map(|entry| entry.writes_bytes))?;
        let attempt_ordinal = u64::try_from(header.try_get::<i64, _>("attempt_ordinal")?)
            .map_err(|_| QuantumRunError::CheckpointConflict)?;
        let predecessor = receipt
            .parent
            .as_ref()
            .map(|parent| (parent.0.as_str(), parent.1.as_str()));
        let digest = manifest_digest(ManifestHeader {
            run_id: &run.id.to_string(),
            attempt_id: &receipt.attempt_id.to_string(),
            attempt_ordinal,
            thread_id: &run.checkpoint_thread_id,
            receipt_namespace: &receipt.checkpoint_namespace,
            addressed: &selection.addressed,
            predecessor,
            graph_id: run.graph.graph_id(),
            graph_revision_sha256: run.graph.revision_sha256().as_str(),
            checkpoint_config_sha256: receipt.checkpoint_config_sha256.as_str(),
            metadata_sha256: receipt.metadata_sha256.as_str(),
            observed_event_sequence: receipt.observed_event_sequence,
            checkpoint_bytes_total,
            metadata_bytes_total,
            writes_bytes_total,
            entries: &entries,
        });
        if header.try_get::<String, _>("attempt_id")? != receipt.attempt_id.to_string()
            || header.try_get::<i64, _>("observed_event_sequence")?
                != i64::try_from(receipt.observed_event_sequence)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || header.try_get::<String, _>("thread_id")? != run.checkpoint_thread_id
            || header.try_get::<String, _>("raw_checkpoint_namespace")? != raw_namespace
            || header.try_get::<String, _>("raw_checkpoint_id")? != receipt.checkpoint_id
            || header.try_get::<Option<String>, _>("parent_checkpoint_namespace")?
                != receipt.parent.as_ref().map(|parent| parent.0.clone())
            || header.try_get::<Option<String>, _>("parent_checkpoint_id")?
                != receipt.parent.as_ref().map(|parent| parent.1.clone())
            || header.try_get::<String, _>("graph_id")? != run.graph.graph_id()
            || header.try_get::<String, _>("graph_revision_sha256")?
                != run.graph.revision_sha256().as_str()
            || header.try_get::<String, _>("checkpoint_config_sha256")?
                != receipt.checkpoint_config_sha256.as_str()
            || header.try_get::<String, _>("metadata_sha256")? != receipt.metadata_sha256.as_str()
            || header.try_get::<i64, _>("entry_count")?
                != i64::try_from(entries.len()).map_err(|_| QuantumRunError::CheckpointConflict)?
            || header.try_get::<String, _>("manifest_sha256")? != digest.as_str()
            || header.try_get::<i64, _>("checkpoint_bytes_total")?
                != i64::try_from(checkpoint_bytes_total)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || header.try_get::<i64, _>("metadata_bytes_total")?
                != i64::try_from(metadata_bytes_total)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || header.try_get::<i64, _>("writes_bytes_total")?
                != i64::try_from(writes_bytes_total)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || header.try_get::<i64, _>("saver_format_version")? != 1
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        transaction.commit().await?;
        verify_official_readback(&self.raw, &run.checkpoint_thread_id, &entries).await?;

        let mut transaction = self.store.pool.begin_with("BEGIN IMMEDIATE").await?;
        let locked_run = quantum_run::load_run(&mut transaction, &run.id).await?;
        let locked_receipt = quantum_run::load_checkpoint(
            &mut transaction,
            &run.id,
            &receipt.checkpoint_namespace,
            &receipt.checkpoint_id,
        )
        .await?;
        let mut locked_entries = Vec::with_capacity(entries.len());
        for entry in &entries {
            let mut locked =
                read_manifest_entry(&mut transaction, &run.checkpoint_thread_id, &entry.address)
                    .await?;
            locked.role = entry.role;
            locked_entries.push(locked);
        }
        if locked_run != run || locked_receipt != *receipt || locked_entries != entries {
            return Err(QuantumRunError::CheckpointConflict);
        }
        transaction.commit().await?;
        Ok(VerifiedResumeCheckpoint {
            prepared: self,
            receipt: receipt.clone(),
            selected,
            dependencies,
        })
    }

    /// Activation succeeds only after the exact attempt has durably entered `dispatched`.
    pub async fn activate(
        self,
        dispatch: &mut DispatchedAttempt,
    ) -> std::result::Result<ActiveQuantumSaver, QuantumRunError> {
        self.activate_scoped(dispatch, BTreeSet::new(), BTreeSet::new(), None)
            .await
    }

    async fn activate_retained(
        prepared: &mut Option<Self>,
        dispatch: &mut DispatchedAttempt,
    ) -> std::result::Result<ActiveQuantumSaver, QuantumRunError> {
        let saver = prepared.as_ref().ok_or(QuantumRunError::StaleCapability)?;
        let operation = saver.validate_activation(dispatch, false).await?;
        dispatch.consume_saver_activation()?;
        let saver = prepared.take().ok_or(QuantumRunError::StaleCapability)?;
        Ok(saver.build_active(operation, dispatch, BTreeSet::new(), BTreeSet::new(), None))
    }

    async fn activate_scoped(
        self,
        dispatch: &mut DispatchedAttempt,
        selected: BTreeSet<RawAddress>,
        dependencies: BTreeSet<RawAddress>,
        predecessor: Option<QuantumCheckpointReceipt>,
    ) -> std::result::Result<ActiveQuantumSaver, QuantumRunError> {
        let operation = self
            .validate_activation(dispatch, predecessor.is_some())
            .await?;
        dispatch.consume_saver_activation()?;
        Ok(self.build_active(operation, dispatch, selected, dependencies, predecessor))
    }

    async fn validate_activation(
        &self,
        dispatch: &DispatchedAttempt,
        has_predecessor: bool,
    ) -> std::result::Result<QuantumAttemptOperation, QuantumRunError> {
        if dispatch.run_id() != &self.run.id || dispatch.revision() != self.run.revision + 2 {
            return Err(QuantumRunError::StaleCapability);
        }
        let row = sqlx::query(
            "SELECT r.state AS run_state, r.active_attempt_id, r.revision, \
             a.operation, a.state AS attempt_state \
             FROM quantum_runs r \
             JOIN quantum_run_attempts a ON a.run_id = r.id AND a.id = r.active_attempt_id \
             WHERE r.id = ? AND a.id = ?",
        )
        .bind(self.run.id.to_string())
        .bind(dispatch.attempt_id().to_string())
        .fetch_optional(&self.store.pool)
        .await?
        .ok_or(QuantumRunError::StaleCapability)?;
        if row.try_get::<String, _>("run_state")? != "running"
            || row.try_get::<String, _>("attempt_state")? != "dispatched"
            || row.try_get::<String, _>("active_attempt_id")? != dispatch.attempt_id().to_string()
            || u64::try_from(row.try_get::<i64, _>("revision")?)
                .map_err(|_| QuantumRunError::StaleCapability)?
                != dispatch.revision()
        {
            return Err(QuantumRunError::StaleCapability);
        }
        let operation = match row.try_get::<String, _>("operation")?.as_str() {
            "start" => QuantumAttemptOperation::Start,
            "retry" => QuantumAttemptOperation::Retry,
            "resume" if has_predecessor => QuantumAttemptOperation::Resume,
            "resume" => return Err(QuantumRunError::CheckpointConflict),
            _ => {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "invalid active quantum saver operation".into(),
                )));
            }
        };
        Ok(operation)
    }

    fn build_active(
        self,
        operation: QuantumAttemptOperation,
        dispatch: &DispatchedAttempt,
        selected: BTreeSet<RawAddress>,
        dependencies: BTreeSet<RawAddress>,
        predecessor: Option<QuantumCheckpointReceipt>,
    ) -> ActiveQuantumSaver {
        let core = Arc::new(ProxyCore {
            raw: self.raw,
            thread_id: self.run.checkpoint_thread_id.clone(),
            run_id: self.run.id.to_string(),
            attempt_id: dispatch.attempt_id().to_string(),
            graph_id: self.run.graph.graph_id().to_owned(),
            graph_revision_sha256: self.run.graph.revision_sha256().as_str().to_owned(),
            selected,
            dependencies,
            state: Mutex::new(ScopeState::default()),
            changed: Notify::new(),
        });
        let proxy = Arc::new(ScopedSaverProxy { core: core.clone() });
        let saver = Saver::from_base(proxy.clone());
        ActiveQuantumSaver {
            store: self.store,
            run: self.run,
            operation,
            saver: Some(saver),
            #[cfg(test)]
            proxy,
            core,
            predecessor,
            #[cfg(windows)]
            _path_guards: self._path_guards,
        }
    }
}

impl ActiveQuantumSaver {
    #[cfg(test)]
    pub(crate) fn saver(&self) -> &Saver {
        self.saver.as_ref().expect("active saver handle")
    }

    #[cfg(test)]
    pub(super) fn unpolled_put_for_test(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
    ) -> BoxFut<std::result::Result<CheckpointConfig, SaverError>> {
        self.proxy
            .put(config, checkpoint, json!({}), IndexMap::new())
    }

    fn begin_attestation_close(&mut self) {
        {
            let mut state = self.core.state.lock().unwrap();
            assert_eq!(state.phase, Phase::Open, "active saver closes exactly once");
            state.phase = Phase::Closing;
        }
        self.core.changed.notify_waiters();
        drop(self.saver.take());
    }

    async fn await_attestation_quiescence(
        &self,
    ) -> std::result::Result<BTreeMap<String, RawAddress>, WorkStoreError> {
        loop {
            let notified = self.core.changed.notified();
            if self.core.state.lock().unwrap().in_flight == 0 {
                break;
            }
            notified.await;
        }
        let mut state = self.core.state.lock().unwrap();
        let invalid_output = state
            .outputs
            .values()
            .any(|output| *output != OutputState::Committed);
        state.phase = Phase::Closed;
        if state.mutation_poisoned || invalid_output {
            return Err(WorkStoreError::InvalidStoredState(
                "quantum saver did not reach a quiescent committed state".into(),
            ));
        }
        let current_outputs = state.latest_outputs.clone();
        drop(state);
        Ok(current_outputs)
    }

    #[cfg(test)]
    pub(super) async fn close_for_attestation(mut self) -> std::result::Result<(), WorkStoreError> {
        self.begin_attestation_close();
        self.await_attestation_quiescence().await.map(|_| ())
    }

    pub(crate) async fn invoke_compiled(
        mut self,
        graph: Arc<quantum_agent_harness::prelude::Graph>,
        input: quantum_agent_harness::prelude::Input,
        opts: quantum_agent_harness::prelude::RunOpts,
        mut sink: impl FnMut(quantum_agent_harness::quantum_agent::pregel::Event) + Send,
    ) -> QuantumSaverInvocation {
        let mut interrupt = None;
        let graph_result = quantum_agent_harness::prelude::invoke(
            &graph,
            self.saver.as_ref().expect("active saver handle"),
            &self.run.checkpoint_thread_id,
            input,
            &opts,
            &mut |event| {
                if let quantum_agent_harness::quantum_agent::pregel::Event::Interrupt(observed) =
                    &event
                {
                    interrupt = Some(observed.clone());
                }
                sink(event);
            },
        )
        .await;
        let graph_result = match (graph_result, interrupt) {
            (Ok(()), Some(interrupt)) => {
                Err(quantum_agent_harness::prelude::Fail::Interrupt(interrupt))
            }
            (result, _) => result,
        };
        self.begin_attestation_close();
        let saver_result = self
            .await_attestation_quiescence()
            .await
            .map(|current_outputs| QuiescentQuantumSaver {
                active: self,
                current_outputs,
            });
        QuantumSaverInvocation {
            graph: graph_result,
            saver: saver_result,
        }
    }
}

impl WorkStore {
    async fn open_official_quantum_saver(
        &self,
    ) -> std::result::Result<OfficialQuantumSaver, QuantumRunError> {
        let _init_lock = server_lease::acquire_init(&self.home).await?;
        let database = self.home.join("state/engagements/index.sqlite");
        #[cfg(windows)]
        let path_guards = secure_windows_saver_paths(&database)?;
        #[cfg(not(windows))]
        secure_unix_saver_paths(&database)?;
        let connection = open_saver_connection(&database)?;
        let raw = SqliteSaver::from_conn(connection).map_err(|error| {
            QuantumRunError::Store(WorkStoreError::InvalidStoredState(format!(
                "official quantum saver setup failed: {error}"
            )))
        })?;
        #[cfg(not(windows))]
        secure_unix_saver_paths(&database)?;
        Ok(OfficialQuantumSaver {
            raw: Saver::new(raw),
            #[cfg(windows)]
            _path_guards: path_guards,
        })
    }

    /// Open the official SQLite saver on the existing protected WorkStore database.
    pub async fn prepare_quantum_saver(
        &self,
        expected: &QuantumRun,
    ) -> std::result::Result<PreparedQuantumSaver, QuantumRunError> {
        let current = self
            .quantum_run(&expected.id)
            .await?
            .ok_or(QuantumRunError::MissingRun)?;
        if current != *expected || current.active_attempt_id.is_some() {
            return Err(QuantumRunError::StaleRevision);
        }
        if !matches!(
            current.state,
            QuantumRunState::Ready | QuantumRunState::Retryable | QuantumRunState::Paused
        ) {
            return Err(QuantumRunError::InvalidOperation);
        }
        let official = self.open_official_quantum_saver().await?;
        Ok(PreparedQuantumSaver {
            store: self.clone(),
            run: current,
            raw: official.raw,
            #[cfg(windows)]
            _path_guards: official._path_guards,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn claim_verified_quantum_resume(
        &self,
        run_id: &QuantumRunId,
        expected_revision: u64,
        request_id: &RunRequestId,
        verified: VerifiedResumeCheckpoint,
        resume_value_sha256: Option<&Sha256Digest>,
        process_id: &ProcessInstanceId,
        input_sha256: &Sha256Digest,
    ) -> std::result::Result<VerifiedResumeClaimDecision, QuantumRunError> {
        if &verified.receipt.run_id != run_id || verified.prepared.run.revision != expected_revision
        {
            return Err(QuantumRunError::StaleRevision);
        }
        let decision = self
            .claim_quantum_attempt(
                run_id,
                expected_revision,
                request_id,
                ClaimOperation::VerifiedResume {
                    checkpoint: &verified.receipt,
                    verification: &verified,
                    resume_value_sha256,
                },
                process_id,
                input_sha256,
            )
            .await?;
        Ok(match decision {
            ClaimDecision::Claimed(claim) => {
                VerifiedResumeClaimDecision::Claimed(Box::new(VerifiedResumeAttemptClaim {
                    claim,
                    verified,
                    #[cfg(test)]
                    fail_activation_after_dispatch: false,
                }))
            }
            ClaimDecision::Replay(attempt) => VerifiedResumeClaimDecision::Replay(attempt),
            ClaimDecision::Closed(run) => VerifiedResumeClaimDecision::Closed(run),
        })
    }

    pub async fn commit_verified_quantum_resume_dispatch(
        &self,
        pending: &mut PendingVerifiedResumeDispatch,
    ) -> std::result::Result<(DispatchedAttempt, ActiveQuantumSaver), QuantumRunError> {
        if pending.committed.is_none() {
            let dispatch = self.commit_quantum_dispatch(&mut pending.dispatch).await?;
            pending.committed = Some(dispatch);
        }
        pending.activate().await
    }

    pub async fn resolve_verified_quantum_resume_dispatch(
        &self,
        pending: &mut PendingVerifiedResumeDispatch,
    ) -> std::result::Result<VerifiedResumeDispatchResolution, QuantumRunError> {
        if pending.committed.is_none() {
            match self.resolve_quantum_dispatch(&mut pending.dispatch).await? {
                QuantumDispatchResolution::Claimed(claim) => {
                    let verified = pending
                        .verified
                        .take()
                        .ok_or(QuantumRunError::StaleCapability)?;
                    return Ok(VerifiedResumeDispatchResolution::Claimed(Box::new(
                        VerifiedResumeAttemptClaim {
                            claim,
                            verified,
                            #[cfg(test)]
                            fail_activation_after_dispatch: pending.fail_activation_after_dispatch,
                        },
                    )));
                }
                QuantumDispatchResolution::Dispatched(dispatch) => {
                    pending.committed = Some(dispatch);
                }
                QuantumDispatchResolution::Closed(run) => {
                    pending
                        .verified
                        .take()
                        .ok_or(QuantumRunError::StaleCapability)?;
                    return Ok(VerifiedResumeDispatchResolution::Closed(run));
                }
            }
        }
        let resolved = pending.activate().await?;
        Ok(VerifiedResumeDispatchResolution::Dispatched(Box::new(
            resolved,
        )))
    }

    pub(crate) async fn commit_invocation_dispatch(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> std::result::Result<(), QuantumRunError> {
        match &mut pending.state {
            PendingInvocationDispatchState::FreshClaimed { dispatch, .. } => {
                let committed = self.commit_quantum_dispatch(dispatch).await?;
                let state = std::mem::replace(
                    &mut pending.state,
                    PendingInvocationDispatchState::Exhausted,
                );
                let PendingInvocationDispatchState::FreshClaimed { saver, .. } = state else {
                    unreachable!("matched fresh invocation claim")
                };
                pending.state = PendingInvocationDispatchState::FreshDispatched {
                    dispatch: Some(committed),
                    saver,
                };
            }
            PendingInvocationDispatchState::Resume(resume) => {
                let (dispatch, saver) =
                    self.commit_verified_quantum_resume_dispatch(resume).await?;
                pending.state = PendingInvocationDispatchState::Resolved(
                    InvocationDispatchResolution::Dispatched {
                        dispatch,
                        saver: Box::new(saver),
                    },
                );
                return Ok(());
            }
            PendingInvocationDispatchState::FreshDispatched { .. } => {}
            PendingInvocationDispatchState::Resolved(_)
            | PendingInvocationDispatchState::Exhausted => {
                return Err(QuantumRunError::StaleCapability);
            }
        }
        advance_fresh_invocation_activation(pending).await
    }

    pub(crate) async fn resolve_invocation_dispatch(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> std::result::Result<(), QuantumRunError> {
        match &mut pending.state {
            PendingInvocationDispatchState::FreshClaimed { dispatch, .. } => {
                let resolution = self.resolve_quantum_dispatch(dispatch).await?;
                let state = std::mem::replace(
                    &mut pending.state,
                    PendingInvocationDispatchState::Exhausted,
                );
                let PendingInvocationDispatchState::FreshClaimed { mut saver, .. } = state else {
                    unreachable!("matched fresh invocation claim")
                };
                match resolution {
                    QuantumDispatchResolution::Claimed(claim) => {
                        let saver = saver.take().ok_or(QuantumRunError::StaleCapability)?;
                        pending.state = PendingInvocationDispatchState::Resolved(
                            InvocationDispatchResolution::Claimed(PreparedInvocationClaim::Fresh {
                                claim,
                                saver: Box::new(saver),
                            }),
                        );
                        return Ok(());
                    }
                    QuantumDispatchResolution::Dispatched(dispatch) => {
                        pending.state = PendingInvocationDispatchState::FreshDispatched {
                            dispatch: Some(dispatch),
                            saver,
                        };
                    }
                    QuantumDispatchResolution::Closed(_) => {
                        pending.state = PendingInvocationDispatchState::Resolved(
                            InvocationDispatchResolution::Closed,
                        );
                        return Ok(());
                    }
                }
            }
            PendingInvocationDispatchState::Resume(resume) => {
                let resolution = self
                    .resolve_verified_quantum_resume_dispatch(resume)
                    .await?;
                pending.state = PendingInvocationDispatchState::Resolved(match resolution {
                    VerifiedResumeDispatchResolution::Claimed(claim) => {
                        InvocationDispatchResolution::Claimed(PreparedInvocationClaim::Resume(
                            claim,
                        ))
                    }
                    VerifiedResumeDispatchResolution::Dispatched(resolved) => {
                        let (dispatch, saver) = *resolved;
                        InvocationDispatchResolution::Dispatched {
                            dispatch,
                            saver: Box::new(saver),
                        }
                    }
                    VerifiedResumeDispatchResolution::Closed(_) => {
                        InvocationDispatchResolution::Closed
                    }
                });
                return Ok(());
            }
            PendingInvocationDispatchState::FreshDispatched { .. } => {}
            PendingInvocationDispatchState::Resolved(_)
            | PendingInvocationDispatchState::Exhausted => {
                return Err(QuantumRunError::StaleCapability);
            }
        }
        advance_fresh_invocation_activation(pending).await
    }

    pub(crate) async fn commit_invocation_rejection(
        &self,
        pending: &mut PendingInvocationDispatch,
        reason: PreDispatchFailure,
    ) -> std::result::Result<(), QuantumRunError> {
        match pending.rejection {
            Some(stored) if stored != reason => return Err(QuantumRunError::RequestConflict),
            Some(_) => {}
            None => pending.rejection = Some(reason),
        }
        match &mut pending.state {
            PendingInvocationDispatchState::FreshClaimed { dispatch, .. } => {
                self.commit_quantum_dispatch_rejection(dispatch, reason.as_str())
                    .await?
            }
            PendingInvocationDispatchState::Resume(resume) => {
                self.commit_quantum_dispatch_rejection(&mut resume.dispatch, reason.as_str())
                    .await?
            }
            _ => return Err(QuantumRunError::StaleCapability),
        };
        pending.state =
            PendingInvocationDispatchState::Resolved(InvocationDispatchResolution::Closed);
        Ok(())
    }

    pub(crate) async fn resolve_invocation_rejection(
        &self,
        pending: &mut PendingInvocationDispatch,
    ) -> std::result::Result<(), QuantumRunError> {
        let reason = pending.rejection.ok_or(QuantumRunError::StaleCapability)?;
        let resolution = match &mut pending.state {
            PendingInvocationDispatchState::FreshClaimed { dispatch, .. } => {
                self.resolve_quantum_dispatch_rejection(dispatch, reason.as_str())
                    .await?
            }
            PendingInvocationDispatchState::Resume(resume) => {
                self.resolve_quantum_dispatch_rejection(&mut resume.dispatch, reason.as_str())
                    .await?
            }
            _ => return Err(QuantumRunError::StaleCapability),
        };
        let state = std::mem::replace(
            &mut pending.state,
            PendingInvocationDispatchState::Exhausted,
        );
        pending.state = PendingInvocationDispatchState::Resolved(match resolution {
            QuantumDispatchResolution::Claimed(claim) => match state {
                PendingInvocationDispatchState::FreshClaimed { mut saver, .. } => {
                    InvocationDispatchResolution::Claimed(PreparedInvocationClaim::Fresh {
                        claim,
                        saver: Box::new(saver.take().ok_or(QuantumRunError::StaleCapability)?),
                    })
                }
                PendingInvocationDispatchState::Resume(mut resume) => {
                    let verified = resume
                        .verified
                        .take()
                        .ok_or(QuantumRunError::StaleCapability)?;
                    InvocationDispatchResolution::Claimed(PreparedInvocationClaim::Resume(
                        Box::new(VerifiedResumeAttemptClaim {
                            claim,
                            verified,
                            #[cfg(test)]
                            fail_activation_after_dispatch: resume.fail_activation_after_dispatch,
                        }),
                    ))
                }
                _ => return Err(QuantumRunError::StaleCapability),
            },
            QuantumDispatchResolution::Closed(_) => InvocationDispatchResolution::Closed,
            QuantumDispatchResolution::Dispatched(_) => {
                return Err(QuantumRunError::StaleCapability);
            }
        });
        Ok(())
    }

    pub async fn fail_verified_quantum_resume_before_dispatch(
        &self,
        claim: Box<VerifiedResumeAttemptClaim>,
        reason: &str,
    ) -> std::result::Result<QuantumRun, QuantumRunError> {
        let claim = *claim;
        self.fail_quantum_before_dispatch(&claim.claim, reason)
            .await
    }

    async fn prepare_quantum_attestation(
        &self,
        closing: &mut ClosingAttestation,
        dispatch: &DispatchedAttempt,
    ) -> std::result::Result<PreparedAttestation, QuantumRunError> {
        if closing.quiescent_outputs.is_none() {
            closing.quiescent_outputs = Some(closing.active.await_attestation_quiescence().await?);
        }
        let active = &closing.active;
        let selection = closing
            .selection
            .as_ref()
            .ok_or(QuantumRunError::StaleCapability)?;
        let addressed_selection = selection.addressed.clone();
        let frontier = selection.frontier.clone();
        let observed_event_sequence = closing.observed_event_sequence;
        if self.home != active.store.home || dispatch.run_id() != &active.run.id {
            return Err(QuantumRunError::StaleCapability);
        }
        {
            let state = active.core.state.lock().unwrap();
            for (namespace, checkpoint_id) in &frontier {
                let address = RawAddress {
                    namespace: namespace.clone(),
                    checkpoint_id: checkpoint_id.clone(),
                };
                if !active.core.selected.contains(&address)
                    && state.outputs.get(&address) != Some(&OutputState::Committed)
                {
                    return Err(QuantumRunError::CheckpointConflict);
                }
            }
        }
        let mut transaction = self.pool.begin().await?;
        let run = quantum_run::load_run(&mut transaction, dispatch.run_id()).await?;
        quantum_run::validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
        if run.graph != active.run.graph
            || run.checkpoint_thread_id != active.core.thread_id
            || dispatch.attempt_id().to_string() != active.core.attempt_id
        {
            return Err(QuantumRunError::StaleCapability);
        }
        let (attempt_ordinal, operation): (i64, String) = sqlx::query_as(
            "SELECT ordinal, operation FROM quantum_run_attempts \
             WHERE run_id = ? AND id = ? AND state = 'dispatched'",
        )
        .bind(run.id.to_string())
        .bind(dispatch.attempt_id().to_string())
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(QuantumRunError::StaleCapability)?;
        if attempt_ordinal <= 0 || operation != active.operation.as_str() {
            return Err(QuantumRunError::StaleCapability);
        }
        let event_attempt: Option<String> = sqlx::query_scalar(
            "SELECT attempt_id FROM quantum_run_events WHERE run_id = ? AND sequence = ?",
        )
        .bind(run.id.to_string())
        .bind(
            i64::try_from(observed_event_sequence)
                .map_err(|_| QuantumRunError::CheckpointConflict)?,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let dispatch_attempt_id = dispatch.attempt_id().to_string();
        if event_attempt.as_deref() != Some(dispatch_attempt_id.as_str()) {
            return Err(QuantumRunError::CheckpointConflict);
        }

        let entries =
            read_manifest_entries(&mut transaction, &run.checkpoint_thread_id, &frontier).await?;
        for entry in &entries {
            let owner_attempt = reserved_metadata_attempt(
                entry,
                &active.core.run_id,
                &active.core.graph_id,
                &active.core.graph_revision_sha256,
            )?;
            let owner_exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM quantum_run_attempts WHERE run_id = ? AND id = ?",
            )
            .bind(&active.core.run_id)
            .bind(owner_attempt)
            .fetch_one(&mut *transaction)
            .await?;
            if owner_exists != 1 {
                return Err(QuantumRunError::CheckpointConflict);
            }
        }
        let addressed = entries
            .iter()
            .find(|entry| entry.address == addressed_selection)
            .ok_or(QuantumRunError::CheckpointConflict)?;
        if addressed.role != ManifestRole::Selected {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let checkpoint_bytes_total =
            checked_total(entries.iter().map(|entry| entry.checkpoint.len()))?;
        let metadata_bytes_total = checked_total(entries.iter().map(|entry| entry.metadata.len()))?;
        let writes_bytes_total = checked_total(entries.iter().map(|entry| entry.writes_bytes))?;
        let receipt_namespace = receipt_namespace_key(&addressed_selection.namespace);
        let checkpoint_map = Value::Object(
            frontier
                .iter()
                .map(|(namespace, checkpoint_id)| {
                    (namespace.clone(), Value::String(checkpoint_id.clone()))
                })
                .collect(),
        );
        let receipt_config = json!({
            "configurable": {
                "thread_id": run.checkpoint_thread_id,
                "checkpoint_ns": receipt_namespace,
                "checkpoint_id": addressed_selection.checkpoint_id,
            },
            "decepticon": {
                "raw_checkpoint_namespace": addressed_selection.namespace,
                "checkpoint_map": checkpoint_map,
            },
        });
        let (checkpoint_map_json, _) =
            quantum_run::canonical_json(&receipt_config, MAX_STRUCTURED_BYTES)?;
        let checkpoint_config_sha256 = quantum_run::checkpoint_config_digest(
            &run,
            &receipt_namespace,
            &addressed_selection.checkpoint_id,
            &checkpoint_map_json,
        );
        let metadata_sha256 = Sha256Digest::of_bytes(&addressed.metadata);
        let now = chrono::Utc::now().to_rfc3339();
        let run_id = run.id.to_string();
        let predecessor = active.predecessor.as_ref().map(|receipt| {
            (
                receipt.checkpoint_namespace.as_str(),
                receipt.checkpoint_id.as_str(),
            )
        });
        if (active.operation == QuantumAttemptOperation::Resume) != predecessor.is_some() {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let manifest_sha256 = manifest_digest(ManifestHeader {
            run_id: &run_id,
            attempt_id: &dispatch_attempt_id,
            attempt_ordinal: u64::try_from(attempt_ordinal)
                .map_err(|_| QuantumRunError::CheckpointConflict)?,
            thread_id: &run.checkpoint_thread_id,
            receipt_namespace: &receipt_namespace,
            addressed: &addressed_selection,
            predecessor,
            graph_id: run.graph.graph_id(),
            graph_revision_sha256: run.graph.revision_sha256().as_str(),
            checkpoint_config_sha256: checkpoint_config_sha256.as_str(),
            metadata_sha256: metadata_sha256.as_str(),
            observed_event_sequence,
            checkpoint_bytes_total,
            metadata_bytes_total,
            writes_bytes_total,
            entries: &entries,
        });

        transaction.commit().await?;
        verify_official_readback(&active.core.raw, &run.checkpoint_thread_id, &entries).await?;

        let home = active.store.home.clone();
        let operation = active.operation;
        let predecessor = predecessor
            .map(|(namespace, checkpoint_id)| (namespace.to_owned(), checkpoint_id.to_owned()));
        let selection = closing
            .selection
            .take()
            .ok_or(QuantumRunError::StaleCapability)?;
        Ok(PreparedAttestation {
            home,
            run_id,
            run,
            operation,
            selection,
            observed_event_sequence,
            attempt_ordinal,
            predecessor,
            entries,
            checkpoint_bytes_total,
            metadata_bytes_total,
            writes_bytes_total,
            receipt_namespace,
            checkpoint_map_json,
            checkpoint_config_sha256,
            metadata_sha256,
            manifest_sha256,
            attached_at: now,
            final_commit_started: false,
        })
    }

    async fn advance_quantum_attestation(
        &self,
        pending: &mut PendingQuantumAttestation,
    ) -> std::result::Result<(), QuantumRunError> {
        let dispatch = pending
            .dispatch
            .as_ref()
            .ok_or(QuantumRunError::StaleCapability)?;
        if let PendingAttestationState::Closing(closing) = &mut pending.state {
            let prepared = self.prepare_quantum_attestation(closing, dispatch).await?;
            pending.state = PendingAttestationState::Prepared(prepared);
        }
        if let PendingAttestationState::Prepared(prepared) = &mut pending.state {
            let checkpoint = resolve_prepared_attestation(self, prepared, dispatch).await?;
            pending.state = PendingAttestationState::Confirmed(checkpoint);
        }
        match pending.state {
            PendingAttestationState::Confirmed(_) => Ok(()),
            _ => Err(QuantumRunError::StaleCapability),
        }
    }

    pub async fn commit_quantum_attestation(
        &self,
        pending: &mut PendingQuantumAttestation,
    ) -> std::result::Result<(), QuantumRunError> {
        self.advance_quantum_attestation(pending).await
    }

    pub async fn resolve_quantum_attestation(
        &self,
        pending: &mut PendingQuantumAttestation,
    ) -> std::result::Result<(), QuantumRunError> {
        self.advance_quantum_attestation(pending).await
    }

    async fn verify_graph_stopped_evidence(
        &self,
        dispatch: &DispatchedAttempt,
        observed_event_sequence: u64,
        expected_outcome: DurableGraphOutcome,
    ) -> std::result::Result<(), QuantumRunError> {
        if dispatch.last_event_sequence() != observed_event_sequence {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = quantum_run::load_run(&mut transaction, dispatch.run_id()).await?;
        quantum_run::validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
        let row: Option<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT e.attempt_id, e.kind, e.payload_json, e.payload_sha256, c.request_sha256 \
             FROM quantum_run_events e JOIN quantum_observation_commits c \
               ON c.run_id = e.run_id AND c.event_sequence = e.sequence \
               AND c.attempt_id = e.attempt_id \
             WHERE e.run_id = ? AND e.sequence = ? AND c.decision = 'recorded'",
        )
        .bind(dispatch.run_id().to_string())
        .bind(
            i64::try_from(observed_event_sequence)
                .map_err(|_| QuantumRunError::CheckpointConflict)?,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let Some((attempt_id, kind, payload_json, payload_sha256, request_sha256)) = row else {
            return Err(QuantumRunError::CheckpointConflict);
        };
        let payload: Value =
            serde_json::from_str(&payload_json).map_err(|_| QuantumRunError::CheckpointConflict)?;
        let (canonical, canonical_sha256) =
            quantum_run::canonical_json(&payload, 32 * 1024).map_err(QuantumRunError::Store)?;
        let expected_payload = json!({
            "kind": "graph_stopped",
            "body": {"outcome": expected_outcome.as_str()},
        });
        if attempt_id != dispatch.attempt_id().to_string()
            || kind != "observation"
            || canonical != payload_json
            || canonical_sha256 != payload_sha256
            || canonical_sha256 != request_sha256
            || payload != expected_payload
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn advance_quantum_invocation_seal(
        &self,
        pending: &mut PendingQuantumInvocationSeal,
    ) -> std::result::Result<(), QuantumRunError> {
        if let PendingInvocationSealState::Prepared {
            dispatch,
            observed_event_sequence,
            expected_outcome,
            ..
        } = &pending.state
        {
            self.verify_graph_stopped_evidence(
                dispatch,
                *observed_event_sequence,
                *expected_outcome,
            )
            .await?;
            let state =
                std::mem::replace(&mut pending.state, PendingInvocationSealState::Exhausted);
            let PendingInvocationSealState::Prepared {
                saver,
                dispatch,
                observed_event_sequence,
                expected_outcome: _,
            } = state
            else {
                unreachable!("matched prepared invocation seal")
            };
            if saver.current_outputs.is_empty() {
                pending.state = PendingInvocationSealState::Confirmed(
                    SealedQuantumInvocation::NoCheckpoint(dispatch),
                );
            } else {
                pending.state = PendingInvocationSealState::Attesting(
                    PendingQuantumAttestation::begin_quiescent(
                        saver,
                        dispatch,
                        observed_event_sequence,
                    )?,
                );
            }
        }
        if let PendingInvocationSealState::Attesting(attestation) = &mut pending.state {
            self.advance_quantum_attestation(attestation).await?;
            let sealed = attestation.finish()?;
            pending.state = PendingInvocationSealState::Confirmed(
                SealedQuantumInvocation::Checkpointed(Box::new(sealed)),
            );
        }
        match pending.state {
            PendingInvocationSealState::Confirmed(_) => Ok(()),
            _ => Err(QuantumRunError::StaleCapability),
        }
    }

    pub(crate) async fn commit_quantum_invocation_seal(
        &self,
        pending: &mut PendingQuantumInvocationSeal,
    ) -> std::result::Result<(), QuantumRunError> {
        self.advance_quantum_invocation_seal(pending).await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Seal) {
            return Err(QuantumRunError::Store(
                super::WorkStoreError::InvalidStoredState(
                    "injected invocation-seal acknowledgement loss".into(),
                ),
            ));
        }
        Ok(())
    }

    pub(crate) async fn resolve_quantum_invocation_seal(
        &self,
        pending: &mut PendingQuantumInvocationSeal,
    ) -> std::result::Result<(), QuantumRunError> {
        self.advance_quantum_invocation_seal(pending).await
    }
}

async fn advance_fresh_invocation_activation(
    pending: &mut PendingInvocationDispatch,
) -> std::result::Result<(), QuantumRunError> {
    let PendingInvocationDispatchState::FreshDispatched { dispatch, saver } = &mut pending.state
    else {
        return Err(QuantumRunError::StaleCapability);
    };
    let dispatch_ref = dispatch.as_mut().ok_or(QuantumRunError::StaleCapability)?;
    let active = PreparedQuantumSaver::activate_retained(saver, dispatch_ref).await?;
    let dispatch = dispatch.take().ok_or(QuantumRunError::StaleCapability)?;
    pending.state =
        PendingInvocationDispatchState::Resolved(InvocationDispatchResolution::Dispatched {
            dispatch,
            saver: Box::new(active),
        });
    Ok(())
}

async fn resolve_prepared_attestation(
    store: &WorkStore,
    prepared: &mut PreparedAttestation,
    dispatch: &DispatchedAttempt,
) -> std::result::Result<AttestedQuantumCheckpoint, QuantumRunError> {
    if store.home != prepared.home || dispatch.run_id() != &prepared.run.id {
        return Err(QuantumRunError::StaleCapability);
    }
    let official = store.open_official_quantum_saver().await?;
    verify_official_readback(
        &official.raw,
        &prepared.run.checkpoint_thread_id,
        &prepared.entries,
    )
    .await?;

    let mut transaction = store.pool.begin_with("BEGIN IMMEDIATE").await?;
    let locked_run = quantum_run::load_run(&mut transaction, dispatch.run_id()).await?;
    quantum_run::validate_dispatch_capability(&mut transaction, &locked_run, dispatch).await?;
    let locked_attempt: Option<(i64, String)> = sqlx::query_as(
        "SELECT ordinal, operation FROM quantum_run_attempts \
         WHERE run_id = ? AND id = ? AND state = 'dispatched'",
    )
    .bind(locked_run.id.to_string())
    .bind(dispatch.attempt_id().to_string())
    .fetch_optional(&mut *transaction)
    .await?;
    let locked_event: Option<String> = sqlx::query_scalar(
        "SELECT attempt_id FROM quantum_run_events WHERE run_id = ? AND sequence = ?",
    )
    .bind(locked_run.id.to_string())
    .bind(
        i64::try_from(prepared.observed_event_sequence)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    let locked_entries = read_manifest_entries(
        &mut transaction,
        &locked_run.checkpoint_thread_id,
        &prepared.selection.frontier,
    )
    .await?;
    let dispatch_attempt_id = dispatch.attempt_id().to_string();
    if locked_run != prepared.run
        || locked_attempt
            != Some((
                prepared.attempt_ordinal,
                prepared.operation.as_str().to_owned(),
            ))
        || locked_event.as_deref() != Some(dispatch_attempt_id.as_str())
        || locked_entries != prepared.entries
    {
        return Err(QuantumRunError::CheckpointConflict);
    }

    let run_id = prepared.run.id.to_string();
    let checkpoint_id = &prepared.selection.addressed.checkpoint_id;
    let receipt_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quantum_run_checkpoints \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
    )
    .bind(&run_id)
    .bind(&prepared.receipt_namespace)
    .bind(checkpoint_id)
    .fetch_one(&mut *transaction)
    .await?;
    let manifest_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quantum_saver_manifests \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
    )
    .bind(&run_id)
    .bind(&prepared.receipt_namespace)
    .bind(checkpoint_id)
    .fetch_one(&mut *transaction)
    .await?;
    let entry_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quantum_saver_manifest_entries \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
    )
    .bind(&run_id)
    .bind(&prepared.receipt_namespace)
    .bind(checkpoint_id)
    .fetch_one(&mut *transaction)
    .await?;

    if receipt_exists == 1
        && manifest_exists == 1
        && entry_count
            == i64::try_from(prepared.entries.len())
                .map_err(|_| QuantumRunError::CheckpointConflict)?
    {
        let attached_at = verify_attestation_replay(
            &mut transaction,
            AttestationReplay::from_prepared(prepared, &dispatch_attempt_id),
        )
        .await?;
        transaction.rollback().await?;
        return Ok(prepared.checkpoint(dispatch, attached_at));
    }
    if receipt_exists != 0 || manifest_exists != 0 || entry_count != 0 {
        return Err(QuantumRunError::CheckpointConflict);
    }

    insert_prepared_attestation(&mut transaction, prepared, dispatch).await?;
    #[cfg(test)]
    if matches!(
        &prepared.selection.test_barrier,
        Some(AttestationTestBarrier::AfterReceiptInsert)
    ) {
        prepared.selection.test_barrier.take();
        return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
            "injected crash after quantum receipt insert".into(),
        )));
    }
    prepared.final_commit_started = true;
    #[cfg(test)]
    if let Some(AttestationTestBarrier::BeforeFinalCommit { entered, release }) =
        prepared.selection.test_barrier.take()
    {
        transaction
            .as_mut()
            .lock_handle()
            .await?
            .set_commit_hook(move || {
                entered.send(()).unwrap();
                release.lock().unwrap().recv().unwrap();
                true
            });
    }
    transaction.commit().await?;
    Ok(prepared.checkpoint(dispatch, prepared.attached_at.clone()))
}

async fn insert_prepared_attestation(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    prepared: &PreparedAttestation,
    dispatch: &DispatchedAttempt,
) -> std::result::Result<(), QuantumRunError> {
    let checkpoint_id = &prepared.selection.addressed.checkpoint_id;
    let predecessor = prepared.predecessor();
    sqlx::query(
        "INSERT INTO quantum_run_checkpoints \
         (run_id, checkpoint_namespace, checkpoint_id, attempt_id, \
          parent_checkpoint_namespace, parent_checkpoint_id, saver_kind, \
          checkpoint_map_json, checkpoint_config_sha256, metadata_sha256, \
          observed_event_sequence, attached_at) \
         VALUES (?, ?, ?, ?, ?, ?, 'quantum_sqlite_v1', ?, ?, ?, ?, ?)",
    )
    .bind(&prepared.run_id)
    .bind(&prepared.receipt_namespace)
    .bind(checkpoint_id)
    .bind(dispatch.attempt_id().to_string())
    .bind(predecessor.map(|value| value.0))
    .bind(predecessor.map(|value| value.1))
    .bind(&prepared.checkpoint_map_json)
    .bind(prepared.checkpoint_config_sha256.as_str())
    .bind(prepared.metadata_sha256.as_str())
    .bind(
        i64::try_from(prepared.observed_event_sequence)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .bind(&prepared.attached_at)
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "INSERT INTO quantum_saver_manifests \
         (run_id, checkpoint_namespace, checkpoint_id, attempt_id, observed_event_sequence, \
          thread_id, raw_checkpoint_namespace, raw_checkpoint_id, \
          parent_checkpoint_namespace, parent_checkpoint_id, attempt_ordinal, graph_id, \
          graph_revision_sha256, checkpoint_config_sha256, metadata_sha256, entry_count, \
          manifest_sha256, checkpoint_bytes_total, metadata_bytes_total, writes_bytes_total, \
          saver_format_version, attested_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)",
    )
    .bind(&prepared.run_id)
    .bind(&prepared.receipt_namespace)
    .bind(checkpoint_id)
    .bind(dispatch.attempt_id().to_string())
    .bind(
        i64::try_from(prepared.observed_event_sequence)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .bind(&prepared.run.checkpoint_thread_id)
    .bind(&prepared.selection.addressed.namespace)
    .bind(checkpoint_id)
    .bind(predecessor.map(|value| value.0))
    .bind(predecessor.map(|value| value.1))
    .bind(prepared.attempt_ordinal)
    .bind(prepared.run.graph.graph_id())
    .bind(prepared.run.graph.revision_sha256().as_str())
    .bind(prepared.checkpoint_config_sha256.as_str())
    .bind(prepared.metadata_sha256.as_str())
    .bind(i64::try_from(prepared.entries.len()).map_err(|_| QuantumRunError::CheckpointConflict)?)
    .bind(prepared.manifest_sha256.as_str())
    .bind(
        i64::try_from(prepared.checkpoint_bytes_total)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .bind(
        i64::try_from(prepared.metadata_bytes_total)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .bind(
        i64::try_from(prepared.writes_bytes_total)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .bind(&prepared.attached_at)
    .execute(&mut **transaction)
    .await?;
    for (ordinal, entry) in prepared.entries.iter().enumerate() {
        sqlx::query(
            "INSERT INTO quantum_saver_manifest_entries \
             (run_id, checkpoint_namespace, checkpoint_id, ordinal, role, \
              raw_checkpoint_namespace, raw_checkpoint_id, parent_checkpoint_id, \
              checkpoint_type, checkpoint_sha256, checkpoint_bytes, metadata_sha256, \
              metadata_bytes, writes_sha256, writes_count, writes_bytes) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&prepared.run_id)
        .bind(&prepared.receipt_namespace)
        .bind(checkpoint_id)
        .bind(i64::try_from(ordinal).map_err(|_| QuantumRunError::CheckpointConflict)?)
        .bind(entry.role.as_str())
        .bind(&entry.address.namespace)
        .bind(&entry.address.checkpoint_id)
        .bind(entry.parent_checkpoint_id.as_deref())
        .bind(&entry.checkpoint_type)
        .bind(hex_digest(&entry.checkpoint))
        .bind(
            i64::try_from(entry.checkpoint.len())
                .map_err(|_| QuantumRunError::CheckpointConflict)?,
        )
        .bind(hex_digest(&entry.metadata))
        .bind(i64::try_from(entry.metadata.len()).map_err(|_| QuantumRunError::CheckpointConflict)?)
        .bind(entry.writes_sha256.as_str())
        .bind(i64::try_from(entry.writes_count).map_err(|_| QuantumRunError::CheckpointConflict)?)
        .bind(i64::try_from(entry.writes_bytes).map_err(|_| QuantumRunError::CheckpointConflict)?)
        .execute(&mut **transaction)
        .await?;
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum ManifestRole {
    Selected,
    Dependency,
}

impl ManifestRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Dependency => "dependency",
        }
    }

    fn tag(self) -> u8 {
        match self {
            Self::Selected => 0,
            Self::Dependency => 1,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct ManifestEntry {
    role: ManifestRole,
    address: RawAddress,
    parent_checkpoint_id: Option<String>,
    checkpoint_type: String,
    checkpoint: Vec<u8>,
    metadata: Vec<u8>,
    writes_sha256: Sha256Digest,
    writes_count: usize,
    writes_bytes: usize,
}

struct AttestationReplay<'a> {
    run_id: &'a str,
    receipt_namespace: &'a str,
    selection: &'a QuantumCheckpointSelection,
    attempt_id: &'a str,
    predecessor: Option<(&'a str, &'a str)>,
    checkpoint_map_json: &'a str,
    checkpoint_config_sha256: &'a Sha256Digest,
    metadata_sha256: &'a Sha256Digest,
    observed_event_sequence: u64,
    attempt_ordinal: i64,
    run: &'a QuantumRun,
    manifest_sha256: &'a Sha256Digest,
    checkpoint_bytes_total: usize,
    metadata_bytes_total: usize,
    writes_bytes_total: usize,
    entries: &'a [ManifestEntry],
    attested_at: &'a str,
}

impl<'a> AttestationReplay<'a> {
    fn from_prepared(prepared: &'a PreparedAttestation, attempt_id: &'a str) -> Self {
        Self {
            run_id: &prepared.run_id,
            receipt_namespace: &prepared.receipt_namespace,
            selection: &prepared.selection,
            attempt_id,
            predecessor: prepared.predecessor(),
            checkpoint_map_json: &prepared.checkpoint_map_json,
            checkpoint_config_sha256: &prepared.checkpoint_config_sha256,
            metadata_sha256: &prepared.metadata_sha256,
            observed_event_sequence: prepared.observed_event_sequence,
            attempt_ordinal: prepared.attempt_ordinal,
            run: &prepared.run,
            manifest_sha256: &prepared.manifest_sha256,
            checkpoint_bytes_total: prepared.checkpoint_bytes_total,
            metadata_bytes_total: prepared.metadata_bytes_total,
            writes_bytes_total: prepared.writes_bytes_total,
            entries: &prepared.entries,
            attested_at: &prepared.attached_at,
        }
    }
}

async fn verify_attestation_replay(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    expected: AttestationReplay<'_>,
) -> std::result::Result<String, QuantumRunError> {
    let observed_event_sequence = i64::try_from(expected.observed_event_sequence)
        .map_err(|_| QuantumRunError::CheckpointConflict)?;
    let entry_count =
        i64::try_from(expected.entries.len()).map_err(|_| QuantumRunError::CheckpointConflict)?;
    let checkpoint_bytes_total = i64::try_from(expected.checkpoint_bytes_total)
        .map_err(|_| QuantumRunError::CheckpointConflict)?;
    let metadata_bytes_total = i64::try_from(expected.metadata_bytes_total)
        .map_err(|_| QuantumRunError::CheckpointConflict)?;
    let writes_bytes_total = i64::try_from(expected.writes_bytes_total)
        .map_err(|_| QuantumRunError::CheckpointConflict)?;
    let receipt = sqlx::query(
        "SELECT attempt_id, parent_checkpoint_namespace, parent_checkpoint_id, saver_kind, \
         checkpoint_map_json, checkpoint_config_sha256, metadata_sha256, \
         observed_event_sequence, attached_at \
         FROM quantum_run_checkpoints \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
    )
    .bind(expected.run_id)
    .bind(expected.receipt_namespace)
    .bind(&expected.selection.addressed.checkpoint_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::CheckpointConflict)?;
    let attached_at: String = receipt.try_get("attached_at")?;
    if receipt.try_get::<String, _>("attempt_id")? != expected.attempt_id
        || receipt.try_get::<Option<String>, _>("parent_checkpoint_namespace")?
            != expected.predecessor.map(|value| value.0.to_owned())
        || receipt.try_get::<Option<String>, _>("parent_checkpoint_id")?
            != expected.predecessor.map(|value| value.1.to_owned())
        || receipt.try_get::<String, _>("saver_kind")? != "quantum_sqlite_v1"
        || receipt.try_get::<String, _>("checkpoint_map_json")? != expected.checkpoint_map_json
        || receipt.try_get::<String, _>("checkpoint_config_sha256")?
            != expected.checkpoint_config_sha256.as_str()
        || receipt.try_get::<String, _>("metadata_sha256")? != expected.metadata_sha256.as_str()
        || receipt.try_get::<i64, _>("observed_event_sequence")? != observed_event_sequence
        || attached_at != expected.attested_at
    {
        return Err(QuantumRunError::CheckpointConflict);
    }

    let manifest = sqlx::query(
        "SELECT attempt_id, observed_event_sequence, thread_id, raw_checkpoint_namespace, \
         raw_checkpoint_id, parent_checkpoint_namespace, parent_checkpoint_id, \
         attempt_ordinal, graph_id, graph_revision_sha256, checkpoint_config_sha256, \
         metadata_sha256, entry_count, manifest_sha256, checkpoint_bytes_total, \
         metadata_bytes_total, writes_bytes_total, saver_format_version, attested_at \
         FROM quantum_saver_manifests \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ?",
    )
    .bind(expected.run_id)
    .bind(expected.receipt_namespace)
    .bind(&expected.selection.addressed.checkpoint_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::CheckpointConflict)?;
    if manifest.try_get::<String, _>("attempt_id")? != expected.attempt_id
        || manifest.try_get::<i64, _>("observed_event_sequence")? != observed_event_sequence
        || manifest.try_get::<String, _>("thread_id")? != expected.run.checkpoint_thread_id
        || manifest.try_get::<String, _>("raw_checkpoint_namespace")?
            != expected.selection.addressed.namespace
        || manifest.try_get::<String, _>("raw_checkpoint_id")?
            != expected.selection.addressed.checkpoint_id
        || manifest.try_get::<Option<String>, _>("parent_checkpoint_namespace")?
            != expected.predecessor.map(|value| value.0.to_owned())
        || manifest.try_get::<Option<String>, _>("parent_checkpoint_id")?
            != expected.predecessor.map(|value| value.1.to_owned())
        || manifest.try_get::<i64, _>("attempt_ordinal")? != expected.attempt_ordinal
        || manifest.try_get::<String, _>("graph_id")? != expected.run.graph.graph_id()
        || manifest.try_get::<String, _>("graph_revision_sha256")?
            != expected.run.graph.revision_sha256().as_str()
        || manifest.try_get::<String, _>("checkpoint_config_sha256")?
            != expected.checkpoint_config_sha256.as_str()
        || manifest.try_get::<String, _>("metadata_sha256")? != expected.metadata_sha256.as_str()
        || manifest.try_get::<i64, _>("entry_count")? != entry_count
        || manifest.try_get::<String, _>("manifest_sha256")? != expected.manifest_sha256.as_str()
        || manifest.try_get::<i64, _>("checkpoint_bytes_total")? != checkpoint_bytes_total
        || manifest.try_get::<i64, _>("metadata_bytes_total")? != metadata_bytes_total
        || manifest.try_get::<i64, _>("writes_bytes_total")? != writes_bytes_total
        || manifest.try_get::<i64, _>("saver_format_version")? != 1
        || manifest.try_get::<String, _>("attested_at")? != expected.attested_at
    {
        return Err(QuantumRunError::CheckpointConflict);
    }

    let entry_rows = sqlx::query(
        "SELECT ordinal, role, raw_checkpoint_namespace, raw_checkpoint_id, \
         parent_checkpoint_id, checkpoint_type, checkpoint_sha256, checkpoint_bytes, \
         metadata_sha256, metadata_bytes, writes_sha256, writes_count, writes_bytes \
         FROM quantum_saver_manifest_entries \
         WHERE run_id = ? AND checkpoint_namespace = ? AND checkpoint_id = ? \
         ORDER BY ordinal",
    )
    .bind(expected.run_id)
    .bind(expected.receipt_namespace)
    .bind(&expected.selection.addressed.checkpoint_id)
    .fetch_all(&mut **transaction)
    .await?;
    if entry_rows.len() != expected.entries.len() {
        return Err(QuantumRunError::CheckpointConflict);
    }
    for (ordinal, (row, entry)) in entry_rows.iter().zip(expected.entries).enumerate() {
        if row.try_get::<i64, _>("ordinal")?
            != i64::try_from(ordinal).map_err(|_| QuantumRunError::CheckpointConflict)?
            || row.try_get::<String, _>("role")? != entry.role.as_str()
            || row.try_get::<String, _>("raw_checkpoint_namespace")? != entry.address.namespace
            || row.try_get::<String, _>("raw_checkpoint_id")? != entry.address.checkpoint_id
            || row.try_get::<Option<String>, _>("parent_checkpoint_id")?
                != entry.parent_checkpoint_id
            || row.try_get::<String, _>("checkpoint_type")? != entry.checkpoint_type
            || row.try_get::<String, _>("checkpoint_sha256")? != hex_digest(&entry.checkpoint)
            || row.try_get::<i64, _>("checkpoint_bytes")?
                != i64::try_from(entry.checkpoint.len())
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || row.try_get::<String, _>("metadata_sha256")? != hex_digest(&entry.metadata)
            || row.try_get::<i64, _>("metadata_bytes")?
                != i64::try_from(entry.metadata.len())
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || row.try_get::<String, _>("writes_sha256")? != entry.writes_sha256.as_str()
            || row.try_get::<i64, _>("writes_count")?
                != i64::try_from(entry.writes_count)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
            || row.try_get::<i64, _>("writes_bytes")?
                != i64::try_from(entry.writes_bytes)
                    .map_err(|_| QuantumRunError::CheckpointConflict)?
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
    }
    Ok(attached_at)
}

async fn read_manifest_entry(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &str,
    address: &RawAddress,
) -> std::result::Result<ManifestEntry, QuantumRunError> {
    let row = sqlx::query(
        "SELECT parent_checkpoint_id, type, checkpoint, metadata FROM checkpoints \
         WHERE thread_id = ? AND checkpoint_ns = ? AND checkpoint_id = ?",
    )
    .bind(thread_id)
    .bind(&address.namespace)
    .bind(&address.checkpoint_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::CheckpointConflict)?;
    let checkpoint_type: Option<String> = row.try_get("type")?;
    let checkpoint: Option<Vec<u8>> = row.try_get("checkpoint")?;
    let metadata: Option<Vec<u8>> = row.try_get("metadata")?;
    let checkpoint_type = checkpoint_type.filter(|value| !value.is_empty() && value.len() <= 64);
    let (Some(checkpoint_type), Some(checkpoint), Some(metadata)) =
        (checkpoint_type, checkpoint, metadata)
    else {
        return Err(QuantumRunError::CheckpointConflict);
    };
    if checkpoint.len() > MAX_MANIFEST_BYTES || metadata.len() > MAX_MANIFEST_BYTES {
        return Err(QuantumRunError::CheckpointConflict);
    }
    let writes = sqlx::query(
        "SELECT task_path, task_id, idx, channel, type, value FROM writes \
         WHERE thread_id = ? AND checkpoint_ns = ? AND checkpoint_id = ? \
         ORDER BY task_path COLLATE BINARY, task_id COLLATE BINARY, idx",
    )
    .bind(thread_id)
    .bind(&address.namespace)
    .bind(&address.checkpoint_id)
    .fetch_all(&mut **transaction)
    .await?;
    if writes.len() > MAX_WRITES {
        return Err(QuantumRunError::CheckpointConflict);
    }
    let mut transcript = Vec::from(&b"decepticon-quantum-writes-v1\0"[..]);
    let mut writes_bytes = 0usize;
    for write in &writes {
        let task_path: String = write.try_get("task_path")?;
        let task_id: String = write.try_get("task_id")?;
        let index: i64 = write.try_get("idx")?;
        let channel: String = write.try_get("channel")?;
        let value_type: Option<String> = write.try_get("type")?;
        let value: Option<Vec<u8>> = write.try_get("value")?;
        let (Some(value_type), Some(value)) = (value_type, value) else {
            return Err(QuantumRunError::CheckpointConflict);
        };
        if task_path.len() > MAX_TASK_PATH_BYTES
            || task_id.is_empty()
            || task_id.len() > MAX_ID_BYTES
            || channel.is_empty()
            || channel.len() > MAX_ID_BYTES
            || value_type.len() > 64
            || value.len() > MAX_TYPED_VALUE_BYTES
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        frame(&mut transcript, task_path.as_bytes());
        frame(&mut transcript, task_id.as_bytes());
        transcript.extend_from_slice(&index.to_be_bytes());
        frame(&mut transcript, channel.as_bytes());
        frame(&mut transcript, value_type.as_bytes());
        frame(&mut transcript, &value);
        writes_bytes = writes_bytes
            .checked_add(value.len())
            .ok_or(QuantumRunError::CheckpointConflict)?;
        if writes_bytes > MAX_MANIFEST_BYTES {
            return Err(QuantumRunError::CheckpointConflict);
        }
    }
    Ok(ManifestEntry {
        role: ManifestRole::Dependency,
        address: address.clone(),
        parent_checkpoint_id: row.try_get("parent_checkpoint_id")?,
        checkpoint_type,
        checkpoint,
        metadata,
        writes_sha256: Sha256Digest::of_bytes(&transcript),
        writes_count: writes.len(),
        writes_bytes,
    })
}

async fn read_manifest_entries(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    thread_id: &str,
    frontier: &BTreeMap<String, String>,
) -> std::result::Result<Vec<ManifestEntry>, QuantumRunError> {
    let mut entries = BTreeMap::<RawAddress, ManifestEntry>::new();
    for (namespace, checkpoint_id) in frontier {
        let selected = RawAddress {
            namespace: namespace.clone(),
            checkpoint_id: checkpoint_id.clone(),
        };
        let mut cursor = Some(selected);
        let mut chain = BTreeSet::new();
        while let Some(address) = cursor {
            if !chain.insert(address.clone()) || entries.len() >= MAX_OUTPUTS {
                return Err(QuantumRunError::CheckpointConflict);
            }
            let mut entry = read_manifest_entry(transaction, thread_id, &address).await?;
            entry.role = if frontier
                .get(&address.namespace)
                .is_some_and(|id| id == &address.checkpoint_id)
            {
                ManifestRole::Selected
            } else {
                ManifestRole::Dependency
            };
            cursor = entry
                .parent_checkpoint_id
                .as_ref()
                .map(|parent| RawAddress {
                    namespace: address.namespace.clone(),
                    checkpoint_id: parent.clone(),
                });
            match entries.get_mut(&address) {
                Some(existing) if entry.role == ManifestRole::Selected => {
                    existing.role = ManifestRole::Selected;
                }
                Some(_) => {}
                None => {
                    entries.insert(address, entry);
                }
            }
        }
    }
    let mut entries = entries.into_values().collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.role
            .cmp(&right.role)
            .then_with(|| left.address.cmp(&right.address))
    });
    if entries.is_empty() || entries.len() > MAX_OUTPUTS {
        return Err(QuantumRunError::CheckpointConflict);
    }
    Ok(entries)
}

async fn verify_official_readback(
    saver: &Saver,
    thread_id: &str,
    entries: &[ManifestEntry],
) -> std::result::Result<(), QuantumRunError> {
    for entry in entries {
        if entry.checkpoint_type != "msgpack" {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let config = CheckpointConfig::new(
            thread_id,
            &entry.address.namespace,
            Some(&entry.address.checkpoint_id),
        );
        let tuple = saver
            .get_tuple(&config)
            .await
            .map_err(|_| QuantumRunError::CheckpointConflict)?
            .ok_or(QuantumRunError::CheckpointConflict)?;
        let expected_parent = entry.parent_checkpoint_id.as_deref();
        let tuple_parent = tuple
            .parent_config
            .as_ref()
            .and_then(|parent| parent.checkpoint_id.as_deref());
        let metadata: Value = serde_json::from_slice(&entry.metadata)
            .map_err(|_| QuantumRunError::CheckpointConflict)?;
        if tuple.config.thread_id != thread_id
            || tuple.config.checkpoint_ns != entry.address.namespace
            || tuple.config.checkpoint_id.as_deref() != Some(entry.address.checkpoint_id.as_str())
            || tuple.checkpoint.id != entry.address.checkpoint_id
            || tuple_parent != expected_parent
            || tuple.metadata != metadata
            || tuple.pending_writes.len() != entry.writes_count
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
        let loaded = saver
            .get(
                thread_id,
                &entry.address.namespace,
                &entry.address.checkpoint_id,
            )
            .await
            .map_err(|_| QuantumRunError::CheckpointConflict)?
            .ok_or(QuantumRunError::CheckpointConflict)?;
        if loaded.ckpt.id != entry.address.checkpoint_id
            || loaded.parent.as_deref() != expected_parent
            || loaded.meta != metadata
            || loaded.pending.len() != entry.writes_count
        {
            return Err(QuantumRunError::CheckpointConflict);
        }
    }
    Ok(())
}

fn reserved_metadata_attempt(
    entry: &ManifestEntry,
    run_id: &str,
    graph_id: &str,
    graph_revision_sha256: &str,
) -> std::result::Result<String, QuantumRunError> {
    let metadata: Value =
        serde_json::from_slice(&entry.metadata).map_err(|_| QuantumRunError::CheckpointConflict)?;
    let reserved = metadata
        .get("decepticon")
        .and_then(Value::as_object)
        .ok_or(QuantumRunError::CheckpointConflict)?;
    let attempt_id = reserved
        .get("attempt_id")
        .and_then(Value::as_str)
        .ok_or(QuantumRunError::CheckpointConflict)?;
    if reserved.get("run_id").and_then(Value::as_str) != Some(run_id)
        || reserved.get("graph_id").and_then(Value::as_str) != Some(graph_id)
        || reserved
            .get("graph_revision_sha256")
            .and_then(Value::as_str)
            != Some(graph_revision_sha256)
    {
        return Err(QuantumRunError::CheckpointConflict);
    }
    Ok(attempt_id.to_owned())
}

fn checked_total(
    mut values: impl Iterator<Item = usize>,
) -> std::result::Result<usize, QuantumRunError> {
    let total = values.try_fold(0usize, |total, value| total.checked_add(value));
    match total {
        Some(total) if total <= MAX_MANIFEST_BYTES => Ok(total),
        _ => Err(QuantumRunError::CheckpointConflict),
    }
}

pub(super) fn receipt_namespace_key(raw_namespace: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"decepticon-quantum-ns-v1\0");
    hasher.update((raw_namespace.len() as u64).to_be_bytes());
    hasher.update(raw_namespace.as_bytes());
    format!("qns_{}", lowercase_hex(&hasher.finalize()))
}

struct ManifestHeader<'a> {
    run_id: &'a str,
    attempt_id: &'a str,
    attempt_ordinal: u64,
    thread_id: &'a str,
    receipt_namespace: &'a str,
    addressed: &'a RawAddress,
    predecessor: Option<(&'a str, &'a str)>,
    graph_id: &'a str,
    graph_revision_sha256: &'a str,
    checkpoint_config_sha256: &'a str,
    metadata_sha256: &'a str,
    observed_event_sequence: u64,
    checkpoint_bytes_total: usize,
    metadata_bytes_total: usize,
    writes_bytes_total: usize,
    entries: &'a [ManifestEntry],
}

fn manifest_digest(header: ManifestHeader<'_>) -> Sha256Digest {
    let mut transcript = Vec::from(&b"decepticon-quantum-manifest-v1\0"[..]);
    transcript.extend_from_slice(&1u64.to_be_bytes());
    frame(&mut transcript, header.run_id.as_bytes());
    frame(&mut transcript, header.attempt_id.as_bytes());
    transcript.extend_from_slice(&header.attempt_ordinal.to_be_bytes());
    frame(&mut transcript, header.thread_id.as_bytes());
    frame(&mut transcript, header.receipt_namespace.as_bytes());
    frame(&mut transcript, header.addressed.namespace.as_bytes());
    frame(&mut transcript, header.addressed.checkpoint_id.as_bytes());
    optional_frame(
        &mut transcript,
        header
            .predecessor
            .map(|predecessor| predecessor.0.as_bytes()),
    );
    optional_frame(
        &mut transcript,
        header
            .predecessor
            .map(|predecessor| predecessor.1.as_bytes()),
    );
    frame(&mut transcript, header.graph_id.as_bytes());
    frame(&mut transcript, header.graph_revision_sha256.as_bytes());
    frame(&mut transcript, header.checkpoint_config_sha256.as_bytes());
    frame(&mut transcript, header.metadata_sha256.as_bytes());
    transcript.extend_from_slice(&header.observed_event_sequence.to_be_bytes());
    transcript.extend_from_slice(&(header.entries.len() as u64).to_be_bytes());
    transcript.extend_from_slice(&(header.checkpoint_bytes_total as u64).to_be_bytes());
    transcript.extend_from_slice(&(header.metadata_bytes_total as u64).to_be_bytes());
    transcript.extend_from_slice(&(header.writes_bytes_total as u64).to_be_bytes());
    for entry in header.entries {
        transcript.push(entry.role.tag());
        frame(&mut transcript, entry.address.namespace.as_bytes());
        frame(&mut transcript, entry.address.checkpoint_id.as_bytes());
        optional_frame(
            &mut transcript,
            entry.parent_checkpoint_id.as_deref().map(str::as_bytes),
        );
        frame(&mut transcript, entry.checkpoint_type.as_bytes());
        frame(&mut transcript, hex_digest(&entry.checkpoint).as_bytes());
        transcript.extend_from_slice(&(entry.checkpoint.len() as u64).to_be_bytes());
        frame(&mut transcript, hex_digest(&entry.metadata).as_bytes());
        transcript.extend_from_slice(&(entry.metadata.len() as u64).to_be_bytes());
        frame(&mut transcript, entry.writes_sha256.as_str().as_bytes());
        transcript.extend_from_slice(&(entry.writes_count as u64).to_be_bytes());
        transcript.extend_from_slice(&(entry.writes_bytes as u64).to_be_bytes());
    }
    Sha256Digest::of_bytes(&transcript)
}

fn frame(transcript: &mut Vec<u8>, value: &[u8]) {
    transcript.extend_from_slice(&(value.len() as u64).to_be_bytes());
    transcript.extend_from_slice(value);
}

fn optional_frame(transcript: &mut Vec<u8>, value: Option<&[u8]>) {
    match value {
        Some(value) => {
            transcript.push(1);
            frame(transcript, value);
        }
        None => transcript.push(0),
    }
}

fn hex_digest(value: &[u8]) -> String {
    lowercase_hex(&Sha256::digest(value))
}

fn lowercase_hex(value: &[u8]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn open_saver_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(database_open_error)?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(database_open_error)?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(database_open_error)?;
    let journal: String = connection
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .map_err(database_open_error)?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum saver did not enter WAL mode".into(),
        ));
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(database_open_error)?;
    Ok(connection)
}

fn database_open_error(error: rusqlite::Error) -> WorkStoreError {
    WorkStoreError::InvalidStoredState(format!("quantum saver database open failed: {error}"))
}

#[cfg(unix)]
fn secure_unix_saver_paths(database: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let parent = database
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(database.to_path_buf()))?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink()
        || !parent_metadata.is_dir()
        || parent_metadata.permissions().mode() & 0o777 != 0o700
    {
        return Err(WorkStoreError::UnsafePath(parent.to_path_buf()));
    }
    for path in saver_files(database) {
        match fs::symlink_metadata(&path) {
            Ok(metadata)
                if !metadata.file_type().is_symlink()
                    && metadata.is_file()
                    && metadata.nlink() == 1 =>
            {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                let verified = fs::symlink_metadata(&path)?;
                if verified.file_type().is_symlink()
                    || !verified.is_file()
                    || verified.nlink() != 1
                    || verified.permissions().mode() & 0o777 != 0o600
                {
                    return Err(WorkStoreError::UnsafePath(path));
                }
            }
            Ok(_) => return Err(WorkStoreError::UnsafePath(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && path != database => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn secure_unix_saver_paths(_database: &Path) -> Result<()> {
    Ok(())
}

fn saver_files(database: &Path) -> impl Iterator<Item = PathBuf> {
    std::iter::once(database.to_path_buf()).chain(
        ["-wal", "-shm", "-journal"]
            .into_iter()
            .map(|suffix| PathBuf::from(format!("{}{suffix}", database.display()))),
    )
}

#[cfg(windows)]
fn secure_windows_saver_paths(database: &Path) -> Result<Vec<fs::File>> {
    let mut guards = vec![super::windows_security::verify_private_path(
        database, false,
    )?];
    for path in saver_files(database).skip(1) {
        match fs::symlink_metadata(&path) {
            Ok(_) => guards.push(super::windows_security::protect_path(&path, false)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(guards)
}

impl ProxyCore {
    fn register_read(self: &Arc<Self>) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        Ok(OperationGuard {
            core: self.clone(),
            poison: None,
            successful: false,
        })
    }

    fn register_put(
        self: &Arc<Self>,
        address: &RawAddress,
    ) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        if !state.outputs.contains_key(address) && state.outputs.len() >= MAX_OUTPUTS {
            state.in_flight -= 1;
            return Err(scope_error("active saver output limit exceeded"));
        }
        match state.outputs.get(address) {
            None | Some(OutputState::ProvisionalWrites) => {}
            Some(OutputState::PendingPut) => {
                state.in_flight -= 1;
                return Err(scope_error("checkpoint body already has a pending writer"));
            }
            Some(OutputState::Committed) => {
                state.in_flight -= 1;
                return Err(scope_error("checkpoint body is already committed"));
            }
            Some(OutputState::Poisoned) => {
                state.in_flight -= 1;
                return Err(scope_error("checkpoint output is poisoned"));
            }
        }
        state
            .outputs
            .insert(address.clone(), OutputState::PendingPut);
        state
            .latest_outputs
            .insert(address.namespace.clone(), address.clone());
        Ok(OperationGuard {
            core: self.clone(),
            poison: Some(address.clone()),
            successful: false,
        })
    }

    fn register_writes(
        self: &Arc<Self>,
        address: &RawAddress,
    ) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        if self.dependencies.contains(address) {
            state.in_flight -= 1;
            return Err(scope_error("dependency checkpoint writes are sealed"));
        }
        if !self.selected.contains(address) && !state.outputs.contains_key(address) {
            if state.outputs.len() >= MAX_OUTPUTS {
                state.in_flight -= 1;
                return Err(scope_error("active saver output limit exceeded"));
            }
            state
                .outputs
                .insert(address.clone(), OutputState::ProvisionalWrites);
        }
        if matches!(state.outputs.get(address), Some(OutputState::Poisoned)) {
            state.in_flight -= 1;
            return Err(scope_error("checkpoint output is poisoned"));
        }
        Ok(OperationGuard {
            core: self.clone(),
            poison: Some(address.clone()),
            successful: false,
        })
    }

    fn authorize_exact(
        &self,
        address: &RawAddress,
    ) -> std::result::Result<OutputState, SaverError> {
        let state = self.state.lock().unwrap();
        if let Some(output) = state.outputs.get(address) {
            return Ok(*output);
        }
        if self.selected.contains(address) || self.dependencies.contains(address) {
            return Ok(OutputState::Committed);
        }
        Err(scope_error(
            "checkpoint address is outside the active saver scope",
        ))
    }

    async fn wait_until_readable(
        &self,
        address: &RawAddress,
    ) -> std::result::Result<(), SaverError> {
        loop {
            let notified = self.changed.notified();
            match self.authorize_exact(address)? {
                OutputState::Committed => return Ok(()),
                OutputState::PendingPut => notified.await,
                OutputState::ProvisionalWrites => {
                    return Err(scope_error("checkpoint body is not committed"));
                }
                OutputState::Poisoned => return Err(scope_error("checkpoint output is poisoned")),
            }
        }
    }

    fn resolve_idless(
        &self,
        namespace: &str,
    ) -> std::result::Result<Option<RawAddress>, SaverError> {
        let state = self.state.lock().unwrap();
        if let Some(output) = state.latest_outputs.get(namespace) {
            return Ok(Some(output.clone()));
        }
        let mut selected = self
            .selected
            .iter()
            .filter(|address| address.namespace == namespace);
        let first = selected.next().cloned();
        if selected.next().is_some() {
            return Err(scope_error(
                "checkpoint namespace has an ambiguous selected frontier",
            ));
        }
        Ok(first)
    }
}

fn register(state: &mut ScopeState) -> std::result::Result<(), SaverError> {
    if state.phase != Phase::Open {
        return Err(scope_error("quantum saver is closing"));
    }
    state.in_flight += 1;
    Ok(())
}

struct OperationGuard {
    core: Arc<ProxyCore>,
    poison: Option<RawAddress>,
    successful: bool,
}

impl OperationGuard {
    fn succeed_put(&mut self, address: &RawAddress) {
        let mut state = self.core.state.lock().unwrap();
        state
            .outputs
            .insert(address.clone(), OutputState::Committed);
        self.successful = true;
        drop(state);
        self.core.changed.notify_waiters();
    }

    fn succeed(&mut self) {
        self.successful = true;
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        let mut state = self.core.state.lock().unwrap();
        if !self.successful
            && let Some(address) = &self.poison
        {
            state.outputs.insert(address.clone(), OutputState::Poisoned);
            state.mutation_poisoned = true;
        }
        state.in_flight = state
            .in_flight
            .checked_sub(1)
            .expect("registered saver operation count");
        drop(state);
        self.core.changed.notify_waiters();
    }
}

impl BaseCheckpointSaver for ScopedSaverProxy {
    fn get_tuple(
        &self,
        mut config: CheckpointConfig,
    ) -> BoxFut<std::result::Result<Option<CheckpointTuple>, SaverError>> {
        let core = self.core.clone();
        let guard = match core.register_read() {
            Ok(guard) => guard,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let resolved = validate_config(&core, &config).and_then(|()| {
            config
                .checkpoint_id
                .as_deref()
                .map(|id| RawAddress::new(&config.checkpoint_ns, id))
                .transpose()
                .and_then(|address| match address {
                    Some(address) => Ok(Some(address)),
                    None => core.resolve_idless(&config.checkpoint_ns),
                })
        });
        Box::pin(async move {
            let mut guard = guard;
            let Some(address) = resolved? else {
                guard.succeed();
                return Ok(None);
            };
            core.wait_until_readable(&address).await?;
            config.thread_id = core.thread_id.clone();
            config.checkpoint_ns = address.namespace;
            config.checkpoint_id = Some(address.checkpoint_id);
            config.any_ns = false;
            config.extra.clear();
            config.metadata.clear();
            let result = core.raw.get_tuple(&config).await;
            if result.is_ok() {
                guard.succeed();
            }
            result
        })
    }

    fn list(
        &self,
        config: Option<CheckpointConfig>,
        filter: Option<Map<String, Value>>,
        before: Option<CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFut<std::result::Result<Vec<CheckpointTuple>, SaverError>> {
        let core = self.core.clone();
        let guard = match core.register_read() {
            Ok(guard) => guard,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let validated = (|| {
            let mut config = config.ok_or_else(|| scope_error("global saver list is disabled"))?;
            validate_config(&core, &config)?;
            if config.any_ns || config.checkpoint_id.is_some() {
                return Err(scope_error("saver list requires one exact namespace scope"));
            }
            if let Some(before) = &before {
                validate_config(&core, before)?;
                if before.checkpoint_ns != config.checkpoint_ns || before.checkpoint_id.is_none() {
                    return Err(scope_error("invalid saver list cursor"));
                }
            }
            validate_json_map(filter.as_ref(), "checkpoint list filter")?;
            if limit.is_some_and(|value| value > MAX_OUTPUTS) {
                return Err(scope_error("checkpoint list limit is too large"));
            }
            config.extra.clear();
            config.metadata.clear();
            Ok(config)
        })();
        Box::pin(async move {
            let mut guard = guard;
            let config = validated?;
            let rows = core
                .raw
                .list_tuples(Some(&config), filter.as_ref(), before.as_ref(), limit)
                .await?;
            let rows = rows
                .into_iter()
                .filter(|tuple| {
                    tuple.config.checkpoint_id.as_deref().is_some_and(|id| {
                        let address = RawAddress {
                            namespace: tuple.config.checkpoint_ns.clone(),
                            checkpoint_id: id.to_owned(),
                        };
                        core.authorize_exact(&address)
                            .is_ok_and(|state| state == OutputState::Committed)
                    })
                })
                .collect();
            guard.succeed();
            Ok(rows)
        })
    }

    fn put(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
        metadata: Value,
        new_versions: IndexMap<String, Value>,
    ) -> BoxFut<std::result::Result<CheckpointConfig, SaverError>> {
        let core = self.core.clone();
        let prepared = (|| {
            validate_config(&core, &config)?;
            validate_checkpoint(&checkpoint, &metadata, &new_versions)?;
            if let Some(parent_id) = &config.checkpoint_id {
                let parent = RawAddress::new(&config.checkpoint_ns, parent_id)?;
                if core.authorize_exact(&parent)? != OutputState::Committed {
                    return Err(scope_error("checkpoint parent body is not committed"));
                }
            }
            let address = RawAddress::new(&config.checkpoint_ns, &checkpoint.id)?;
            let guard = core.register_put(&address)?;
            let stored_config = CheckpointConfig::new(
                &core.thread_id,
                &address.namespace,
                config.checkpoint_id.as_deref(),
            );
            let mut stored_metadata = checkpoint_metadata(&config, &metadata);
            let object = stored_metadata
                .as_object_mut()
                .ok_or_else(|| scope_error("checkpoint metadata must be an object"))?;
            object.insert(
                "decepticon".into(),
                json!({
                    "run_id": core.run_id,
                    "attempt_id": core.attempt_id,
                    "graph_id": core.graph_id,
                    "graph_revision_sha256": core.graph_revision_sha256,
                }),
            );
            validate_json(&stored_metadata, "checkpoint metadata")?;
            Ok((address, guard, stored_config, stored_metadata))
        })();
        Box::pin(async move {
            let (address, mut guard, stored_config, stored_metadata) = prepared?;
            let result = core
                .raw
                .put_checkpoint(&stored_config, checkpoint, &stored_metadata, &new_versions)
                .await;
            match result {
                Ok(config) => {
                    guard.succeed_put(&address);
                    Ok(config)
                }
                Err(error) => Err(error),
            }
        })
    }

    fn put_writes(
        &self,
        config: CheckpointConfig,
        writes: Vec<(String, Typed)>,
        task_id: String,
        task_path: String,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        let core = self.core.clone();
        let prepared = (|| {
            validate_config(&core, &config)?;
            let checkpoint_id = config
                .checkpoint_id
                .as_deref()
                .ok_or_else(|| scope_error("pending writes require a checkpoint ID"))?;
            let address = RawAddress::new(&config.checkpoint_ns, checkpoint_id)?;
            validate_component(&task_id, MAX_ID_BYTES, false, "task ID")?;
            validate_component(&task_path, MAX_TASK_PATH_BYTES, true, "task path")?;
            validate_writes(&writes)?;
            let guard = core.register_writes(&address)?;
            let stored_config = CheckpointConfig::new(
                &core.thread_id,
                &address.namespace,
                Some(&address.checkpoint_id),
            );
            Ok((guard, stored_config))
        })();
        Box::pin(async move {
            let (mut guard, stored_config) = prepared?;
            let result = core
                .raw
                .put_writes_typed(&stored_config, &writes, &task_id, &task_path)
                .await;
            if result.is_ok() {
                guard.succeed();
            }
            result
        })
    }

    fn delete_thread(&self, _thread_id: String) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver deletion is disabled")) })
    }

    fn delete_for_runs(
        &self,
        _run_ids: Vec<String>,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver deletion is disabled")) })
    }

    fn copy_thread(
        &self,
        _source: String,
        _target: String,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver copying is disabled")) })
    }

    fn prune(
        &self,
        _thread_ids: Vec<String>,
        _strategy: PruneStrategy,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver pruning is disabled")) })
    }
}

fn validate_config(
    core: &ProxyCore,
    config: &CheckpointConfig,
) -> std::result::Result<(), SaverError> {
    if config.thread_id != core.thread_id || config.any_ns {
        return Err(scope_error(
            "checkpoint config is outside the active thread scope",
        ));
    }
    validate_component(
        &config.checkpoint_ns,
        MAX_NAMESPACE_BYTES,
        true,
        "checkpoint namespace",
    )?;
    if let Some(id) = &config.checkpoint_id {
        validate_component(id, MAX_ID_BYTES, false, "checkpoint ID")?;
    }
    validate_json_map(Some(&config.extra), "checkpoint config")?;
    validate_json_map(Some(&config.metadata), "checkpoint config metadata")
}

fn validate_checkpoint(
    checkpoint: &Checkpoint,
    metadata: &Value,
    new_versions: &IndexMap<String, Value>,
) -> std::result::Result<(), SaverError> {
    validate_component(&checkpoint.id, MAX_ID_BYTES, false, "checkpoint ID")?;
    validate_component(&checkpoint.ts, MAX_ID_BYTES, true, "checkpoint timestamp")?;
    if checkpoint.channel_values.len() > MAX_WRITES
        || checkpoint.channel_versions.len() > MAX_WRITES
        || checkpoint.versions_seen.len() > MAX_WRITES
    {
        return Err(scope_error("checkpoint collection limit exceeded"));
    }
    let mut total = 0usize;
    for (channel, value) in &checkpoint.channel_values {
        validate_component(channel, MAX_ID_BYTES, false, "channel")?;
        validate_typed(value, &mut total)?;
    }
    let structured = json!({
        "channel_versions": checkpoint.channel_versions,
        "versions_seen": checkpoint.versions_seen,
        "updated_channels": checkpoint.updated_channels,
        "extra": checkpoint.extra,
        "new_versions": new_versions,
    });
    validate_json(&structured, "checkpoint structure")?;
    validate_json(metadata, "checkpoint metadata")
}

fn validate_writes(writes: &[(String, Typed)]) -> std::result::Result<(), SaverError> {
    if writes.len() > MAX_WRITES {
        return Err(scope_error("pending write limit exceeded"));
    }
    let mut total = 0usize;
    for (channel, value) in writes {
        validate_component(channel, MAX_ID_BYTES, false, "channel")?;
        validate_typed(value, &mut total)?;
    }
    Ok(())
}

fn validate_typed(value: &Typed, total: &mut usize) -> std::result::Result<(), SaverError> {
    if value.kind.len() > 64 || value.data.len() > MAX_TYPED_VALUE_BYTES {
        return Err(scope_error("typed checkpoint value exceeds its bound"));
    }
    *total = total
        .checked_add(value.data.len())
        .ok_or_else(|| scope_error("typed checkpoint value total overflowed"))?;
    if *total > MAX_TOTAL_VALUE_BYTES {
        return Err(scope_error(
            "typed checkpoint values exceed their total bound",
        ));
    }
    Ok(())
}

fn validate_component(
    value: &str,
    limit: usize,
    empty_allowed: bool,
    label: &str,
) -> std::result::Result<(), SaverError> {
    if (!empty_allowed && value.is_empty())
        || value.len() > limit
        || value.chars().any(char::is_control)
    {
        Err(scope_error(format!("invalid {label}")))
    } else {
        Ok(())
    }
}

fn validate_json_map(
    value: Option<&Map<String, Value>>,
    label: &str,
) -> std::result::Result<(), SaverError> {
    validate_json(&Value::Object(value.cloned().unwrap_or_default()), label)
}

fn validate_json(value: &Value, label: &str) -> std::result::Result<(), SaverError> {
    let text = crate::evidence_chain::canonical_json(value)
        .map_err(|_| scope_error(format!("invalid {label}")))?;
    if text.len() > MAX_STRUCTURED_BYTES {
        Err(scope_error(format!("{label} exceeds its bound")))
    } else {
        Ok(())
    }
}

fn scope_error(message: impl Into<String>) -> SaverError {
    SaverError::new("ValueError", message)
}

#[cfg(test)]
mod digest_tests {
    use super::*;

    #[test]
    fn manifest_transcript_golden_pins_framing_order_and_digest_relations() {
        let entries = vec![
            ManifestEntry {
                role: ManifestRole::Selected,
                address: RawAddress {
                    namespace: String::new(),
                    checkpoint_id: "root".into(),
                },
                parent_checkpoint_id: None,
                checkpoint_type: "msgpack".into(),
                checkpoint: vec![0x80],
                metadata: b"{}".to_vec(),
                writes_sha256: Sha256Digest::of_bytes(b"selected writes"),
                writes_count: 0,
                writes_bytes: 0,
            },
            ManifestEntry {
                role: ManifestRole::Dependency,
                address: RawAddress {
                    namespace: "nested".into(),
                    checkpoint_id: "child".into(),
                },
                parent_checkpoint_id: Some("parent".into()),
                checkpoint_type: "json".into(),
                checkpoint: br#"{"v":1}"#.to_vec(),
                metadata: br#"{"m":2}"#.to_vec(),
                writes_sha256: Sha256Digest::of_bytes(b"dependency writes"),
                writes_count: 2,
                writes_bytes: 17,
            },
        ];
        let digest = manifest_digest(ManifestHeader {
            run_id: "00000000-0000-0000-0000-000000000001",
            attempt_id: "00000000-0000-0000-0000-000000000002",
            attempt_ordinal: 7,
            thread_id: "thread",
            receipt_namespace: "qns_receipt",
            addressed: &entries[0].address,
            predecessor: Some(("qns_parent", "parent")),
            graph_id: "graph",
            graph_revision_sha256: "1111111111111111111111111111111111111111111111111111111111111111",
            checkpoint_config_sha256: "2222222222222222222222222222222222222222222222222222222222222222",
            metadata_sha256: "3333333333333333333333333333333333333333333333333333333333333333",
            observed_event_sequence: 9,
            checkpoint_bytes_total: 8,
            metadata_bytes_total: 9,
            writes_bytes_total: 17,
            entries: &entries,
        });
        assert_eq!(
            digest.as_str(),
            "e3c10e201a4ef6b2765db6ae580527034c981146c7c6cdc601cc443538e8bab1"
        );
    }
}
