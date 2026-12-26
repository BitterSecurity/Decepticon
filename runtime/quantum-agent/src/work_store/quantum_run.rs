use std::{
    fmt,
    num::{NonZeroU16, NonZeroU32},
    str::FromStr,
};

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, Transaction, sqlite::SqliteRow};
use uuid::Uuid;

use super::{BoundSandboxAuthorization, Result, WorkId, WorkStore, WorkStoreError};

const LAST_ORDINARY_EVENT_SEQUENCE: i64 = 4094;
const FIRST_RESERVED_EVENT_SEQUENCE: i64 = 4095;
const FINAL_RESERVED_EVENT_SEQUENCE: i64 = 4096;
pub(crate) const MAX_OBSERVATION_BYTES: usize = 32 * 1024;
const MAX_CHECKPOINT_MAP_BYTES: usize = 64 * 1024;

macro_rules! uuid_id {
    ($name:ident, $label:literal) => {
        #[derive(Clone, Debug, Eq, Hash, PartialEq)]
        pub struct $name(Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = WorkStoreError;

            fn from_str(value: &str) -> Result<Self> {
                let parsed = Uuid::parse_str(value)
                    .map_err(|_| WorkStoreError::InvalidStoredState($label.into()))?;
                if parsed.to_string() != value {
                    return Err(WorkStoreError::InvalidStoredState($label.into()));
                }
                Ok(Self(parsed))
            }
        }
    };
}

uuid_id!(QuantumRunId, "invalid quantum run ID");
uuid_id!(QuantumAttemptId, "invalid quantum attempt ID");
uuid_id!(RunRequestId, "invalid quantum request ID");
uuid_id!(ProcessInstanceId, "invalid process instance ID");

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn parse(value: &str) -> Result<Self> {
        if valid_sha256(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(WorkStoreError::InvalidInput("invalid SHA-256 digest"))
        }
    }

    pub fn of_bytes(value: &[u8]) -> Self {
        Self(hex_sha256(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunGraphPin {
    graph_id: String,
    revision_sha256: Sha256Digest,
}

impl RunGraphPin {
    pub fn new(graph_id: &str, revision_sha256: Sha256Digest) -> Result<Self> {
        if graph_id.is_empty()
            || graph_id.len() > 128
            || !graph_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(WorkStoreError::InvalidInput("invalid graph ID"));
        }
        Ok(Self {
            graph_id: graph_id.to_owned(),
            revision_sha256,
        })
    }

    pub fn graph_id(&self) -> &str {
        &self.graph_id
    }

    pub fn revision_sha256(&self) -> &Sha256Digest {
        &self.revision_sha256
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredGraphPin(RunGraphPin);

impl StoredGraphPin {
    pub fn graph_id(&self) -> &str {
        self.0.graph_id()
    }

    pub fn revision_sha256(&self) -> &Sha256Digest {
        self.0.revision_sha256()
    }

    fn parse(graph_id: &str, revision_sha256: &str) -> Result<Self> {
        let digest = Sha256Digest::parse(revision_sha256).map_err(|_| {
            WorkStoreError::InvalidStoredState("invalid stored graph revision".into())
        })?;
        RunGraphPin::new(graph_id, digest)
            .map(Self)
            .map_err(|_| WorkStoreError::InvalidStoredState("invalid stored graph pin".into()))
    }
}

impl From<&RunGraphPin> for StoredGraphPin {
    fn from(value: &RunGraphPin) -> Self {
        Self(value.clone())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumRunState {
    Ready,
    Claimed,
    Running,
    Retryable,
    Paused,
    CancelRequested,
    Completed,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

impl QuantumRunState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Retryable => "retryable",
            Self::Paused => "paused",
            Self::CancelRequested => "cancel_requested",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "ready" => Ok(Self::Ready),
            "claimed" => Ok(Self::Claimed),
            "running" => Ok(Self::Running),
            "retryable" => Ok(Self::Retryable),
            "paused" => Ok(Self::Paused),
            "cancel_requested" => Ok(Self::CancelRequested),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            _ => Err(WorkStoreError::InvalidStoredState(format!(
                "invalid quantum run state {value}"
            ))),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumRun {
    pub id: QuantumRunId,
    pub work_id: WorkId,
    pub intent_id: String,
    pub binding_digest: String,
    pub runtime_generation: String,
    pub checkpoint_thread_id: String,
    pub graph: StoredGraphPin,
    pub state: QuantumRunState,
    pub active_attempt_id: Option<QuantumAttemptId>,
    pub latest_attempt_ordinal: u64,
    pub next_event_sequence: u64,
    pub resume_checkpoint: Option<(String, String)>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumAttemptState {
    Claimed,
    FailedBeforeDispatch,
    Dispatched,
    Completed,
    Paused,
    FailedAfterDispatch,
    CancelRequested,
    Cancelled,
    OutcomeUnknown,
}

impl QuantumAttemptState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::FailedBeforeDispatch => "failed_before_dispatch",
            Self::Dispatched => "dispatched",
            Self::Completed => "completed",
            Self::Paused => "paused",
            Self::FailedAfterDispatch => "failed_after_dispatch",
            Self::CancelRequested => "cancel_requested",
            Self::Cancelled => "cancelled",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "claimed" => Ok(Self::Claimed),
            "failed_before_dispatch" => Ok(Self::FailedBeforeDispatch),
            "dispatched" => Ok(Self::Dispatched),
            "completed" => Ok(Self::Completed),
            "paused" => Ok(Self::Paused),
            "failed_after_dispatch" => Ok(Self::FailedAfterDispatch),
            "cancel_requested" => Ok(Self::CancelRequested),
            "cancelled" => Ok(Self::Cancelled),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            _ => Err(WorkStoreError::InvalidStoredState(format!(
                "invalid quantum attempt state {value}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumAttemptOperation {
    Start,
    Retry,
    Resume,
}

impl QuantumAttemptOperation {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Retry => "retry",
            Self::Resume => "resume",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "start" => Ok(Self::Start),
            "retry" => Ok(Self::Retry),
            "resume" => Ok(Self::Resume),
            _ => Err(WorkStoreError::InvalidStoredState(format!(
                "invalid quantum attempt operation {value}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantumEventKind {
    AttemptClaimed,
    AttemptDispatched,
    FailedBeforeDispatch,
    AttemptCompleted,
    AttemptFailed,
    AttemptPaused,
    CancelRequested,
    AttemptCancelled,
    OutcomeUnknown,
    Observation,
    EventBudgetExhausted,
}

impl QuantumEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::AttemptClaimed => "attempt_claimed",
            Self::AttemptDispatched => "attempt_dispatched",
            Self::FailedBeforeDispatch => "failed_before_dispatch",
            Self::AttemptCompleted => "attempt_completed",
            Self::AttemptFailed => "attempt_failed",
            Self::AttemptPaused => "attempt_paused",
            Self::CancelRequested => "cancel_requested",
            Self::AttemptCancelled => "attempt_cancelled",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Observation => "observation",
            Self::EventBudgetExhausted => "event_budget_exhausted",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "attempt_claimed" => Ok(Self::AttemptClaimed),
            "attempt_dispatched" => Ok(Self::AttemptDispatched),
            "failed_before_dispatch" => Ok(Self::FailedBeforeDispatch),
            "attempt_completed" => Ok(Self::AttemptCompleted),
            "attempt_failed" => Ok(Self::AttemptFailed),
            "attempt_paused" => Ok(Self::AttemptPaused),
            "cancel_requested" => Ok(Self::CancelRequested),
            "attempt_cancelled" => Ok(Self::AttemptCancelled),
            "outcome_unknown" => Ok(Self::OutcomeUnknown),
            "observation" => Ok(Self::Observation),
            "event_budget_exhausted" => Ok(Self::EventBudgetExhausted),
            _ => Err(WorkStoreError::InvalidStoredState(format!(
                "invalid quantum event kind {value}"
            ))),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumAttempt {
    pub id: QuantumAttemptId,
    pub run_id: QuantumRunId,
    pub ordinal: u64,
    pub operation: QuantumAttemptOperation,
    pub request_id: RunRequestId,
    pub request_sha256: Sha256Digest,
    pub owner_process_id: ProcessInstanceId,
    pub resume_checkpoint: Option<(String, String)>,
    pub resume_value_sha256: Option<Sha256Digest>,
    pub state: QuantumAttemptState,
    pub claimed_at: String,
    pub dispatched_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumCheckpointReceipt {
    pub run_id: QuantumRunId,
    pub checkpoint_namespace: String,
    pub checkpoint_id: String,
    pub attempt_id: QuantumAttemptId,
    pub parent: Option<(String, String)>,
    pub saver_kind: String,
    pub checkpoint_map_json: String,
    pub checkpoint_config_sha256: Sha256Digest,
    pub metadata_sha256: Sha256Digest,
    pub observed_event_sequence: u64,
    pub attached_at: String,
}

pub enum ClaimOperation<'a> {
    Start,
    Retry,
    VerifiedResume {
        checkpoint: &'a QuantumCheckpointReceipt,
        verification: &'a super::quantum_saver::VerifiedResumeCheckpoint,
        resume_value_sha256: Option<&'a Sha256Digest>,
    },
}

#[derive(Debug)]
pub struct AttemptClaim {
    run_id: QuantumRunId,
    attempt_id: QuantumAttemptId,
    token: [u8; 32],
    revision: u64,
}

impl AttemptClaim {
    pub fn attempt_id(&self) -> &QuantumAttemptId {
        &self.attempt_id
    }

    pub fn into_pending_dispatch(self) -> PendingQuantumDispatch {
        PendingQuantumDispatch {
            state: PendingDispatchState::Prepared(self),
        }
    }
}

#[derive(Debug)]
enum PendingDispatchState {
    Prepared(AttemptClaim),
    Indeterminate(AttemptClaim),
    Exhausted,
}

#[derive(Debug)]
pub struct PendingQuantumDispatch {
    state: PendingDispatchState,
}

impl PendingQuantumDispatch {
    pub(super) fn begin(&mut self) -> RunResult<()> {
        let state = std::mem::replace(&mut self.state, PendingDispatchState::Exhausted);
        match state {
            PendingDispatchState::Prepared(claim) => {
                self.state = PendingDispatchState::Indeterminate(claim);
                Ok(())
            }
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    pub(super) fn claim(&self) -> RunResult<&AttemptClaim> {
        match &self.state {
            PendingDispatchState::Prepared(claim) | PendingDispatchState::Indeterminate(claim) => {
                Ok(claim)
            }
            PendingDispatchState::Exhausted => Err(QuantumRunError::StaleCapability),
        }
    }

    pub(super) fn take_claim(&mut self) -> RunResult<AttemptClaim> {
        match std::mem::replace(&mut self.state, PendingDispatchState::Exhausted) {
            PendingDispatchState::Prepared(claim) | PendingDispatchState::Indeterminate(claim) => {
                Ok(claim)
            }
            PendingDispatchState::Exhausted => Err(QuantumRunError::StaleCapability),
        }
    }
}

#[derive(Debug)]
pub enum QuantumDispatchResolution {
    Claimed(AttemptClaim),
    Dispatched(DispatchedAttempt),
    Closed(Box<QuantumRun>),
}

#[derive(Debug)]
pub struct DispatchedAttempt {
    run_id: QuantumRunId,
    attempt_id: QuantumAttemptId,
    token: [u8; 32],
    revision: u64,
    last_event_sequence: u64,
    next_observation_ordinal: NonZeroU32,
    saver_activation: Option<SaverActivationPermit>,
}

#[derive(Debug)]
struct SaverActivationPermit;

impl DispatchedAttempt {
    pub fn attempt_id(&self) -> &QuantumAttemptId {
        &self.attempt_id
    }

    pub(super) fn run_id(&self) -> &QuantumRunId {
        &self.run_id
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn last_event_sequence(&self) -> u64 {
        self.last_event_sequence
    }

    pub(super) fn consume_saver_activation(&mut self) -> RunResult<()> {
        self.saver_activation
            .take()
            .map(|_| ())
            .ok_or(QuantumRunError::StaleCapability)
    }

    pub(crate) fn prepare_observation(
        self,
        observation: DurableQuantumObservation,
    ) -> RunResult<PendingQuantumObservation> {
        if self.next_observation_ordinal.get() > 4095 {
            return Err(QuantumRunError::EventBudgetExhausted);
        }
        let payload = durable_observation_payload(observation)?;
        let (_, digest) = canonical_json(&payload, MAX_OBSERVATION_BYTES)?;
        Ok(PendingQuantumObservation {
            state: PendingObservationState::Prepared {
                ordinal: QuantumObservationOrdinal(self.next_observation_ordinal),
                dispatch: self,
                payload,
                request_sha256: Sha256Digest(digest),
            },
        })
    }

    pub(crate) fn prepare_cancel(self, reason: CancelReason) -> RunResult<PendingQuantumCancel> {
        Ok(PendingQuantumCancel {
            state: PendingCancelState::Prepared {
                dispatch: self,
                reason,
            },
        })
    }
}

impl PendingQuantumObservation {
    fn begin(&mut self) -> RunResult<()> {
        let state = std::mem::replace(&mut self.state, PendingObservationState::Exhausted);
        self.state = match state {
            PendingObservationState::Prepared {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            } => PendingObservationState::Indeterminate {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            },
            state => {
                self.state = state;
                return Err(QuantumRunError::StaleCapability);
            }
        };
        Ok(())
    }

    fn pending(
        &self,
    ) -> RunResult<(
        &DispatchedAttempt,
        QuantumObservationOrdinal,
        &Value,
        &Sha256Digest,
    )> {
        match &self.state {
            PendingObservationState::Prepared {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            }
            | PendingObservationState::Indeterminate {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            } => Ok((dispatch, *ordinal, payload, request_sha256)),
            PendingObservationState::Resolved(_) | PendingObservationState::Exhausted => {
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    fn take_pending(
        &mut self,
    ) -> RunResult<(
        DispatchedAttempt,
        QuantumObservationOrdinal,
        Value,
        Sha256Digest,
    )> {
        match std::mem::replace(&mut self.state, PendingObservationState::Exhausted) {
            PendingObservationState::Prepared {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            }
            | PendingObservationState::Indeterminate {
                dispatch,
                ordinal,
                payload,
                request_sha256,
            } => Ok((dispatch, ordinal, payload, request_sha256)),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    pub(crate) fn finish(&mut self) -> RunResult<ObservationCommitResolution> {
        match std::mem::replace(&mut self.state, PendingObservationState::Exhausted) {
            PendingObservationState::Resolved(resolution) => Ok(resolution),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }
}

#[derive(Debug)]
pub struct CancelRequestedAttempt {
    run_id: QuantumRunId,
    attempt_id: QuantumAttemptId,
    token: [u8; 32],
    revision: u64,
    last_event_sequence: u64,
}

#[derive(Debug)]
pub(crate) enum CancelCommitResolution {
    Absent(DispatchedAttempt),
    Requested(CancelRequestedAttempt),
}

#[derive(Debug)]
enum PendingCancelState {
    Prepared {
        dispatch: DispatchedAttempt,
        reason: CancelReason,
    },
    Indeterminate {
        dispatch: DispatchedAttempt,
        reason: CancelReason,
    },
    Resolved(CancelCommitResolution),
    Exhausted,
}

#[derive(Debug)]
pub(crate) struct PendingQuantumCancel {
    state: PendingCancelState,
}

impl PendingQuantumCancel {
    fn begin(&mut self) -> RunResult<()> {
        self.state = match std::mem::replace(&mut self.state, PendingCancelState::Exhausted) {
            PendingCancelState::Prepared { dispatch, reason } => {
                PendingCancelState::Indeterminate { dispatch, reason }
            }
            state => {
                self.state = state;
                return Err(QuantumRunError::StaleCapability);
            }
        };
        Ok(())
    }

    fn pending(&self) -> RunResult<(&DispatchedAttempt, CancelReason)> {
        match &self.state {
            PendingCancelState::Prepared { dispatch, reason }
            | PendingCancelState::Indeterminate { dispatch, reason } => Ok((dispatch, *reason)),
            PendingCancelState::Resolved(_) | PendingCancelState::Exhausted => {
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    fn take_pending(&mut self) -> RunResult<(DispatchedAttempt, CancelReason)> {
        match std::mem::replace(&mut self.state, PendingCancelState::Exhausted) {
            PendingCancelState::Prepared { dispatch, reason }
            | PendingCancelState::Indeterminate { dispatch, reason } => Ok((dispatch, reason)),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    pub(crate) fn finish(&mut self) -> RunResult<CancelCommitResolution> {
        match std::mem::replace(&mut self.state, PendingCancelState::Exhausted) {
            PendingCancelState::Resolved(resolution) => Ok(resolution),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum TerminalAuthority {
    Running(DispatchedAttempt),
    Cancelling(CancelRequestedAttempt),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TerminalIntent {
    Completed,
    Paused(Box<QuantumCheckpointReceipt>),
    Failed { code: String },
    Cancelled,
    OutcomeUnknown { reason: String },
}

#[derive(Debug)]
pub(crate) enum TerminalCommitResolution {
    Active(TerminalAuthority),
    Closed(Box<QuantumRun>),
}

#[derive(Debug)]
enum PendingTerminalState {
    Prepared {
        authority: TerminalAuthority,
        intent: TerminalIntent,
    },
    Indeterminate {
        authority: TerminalAuthority,
        intent: TerminalIntent,
    },
    Resolved(TerminalCommitResolution),
    Exhausted,
}

#[derive(Debug)]
pub(crate) struct PendingQuantumTerminal {
    state: PendingTerminalState,
}

impl TerminalAuthority {
    pub(crate) fn prepare_terminal(
        self,
        intent: TerminalIntent,
    ) -> RunResult<PendingQuantumTerminal> {
        match (&self, &intent) {
            (Self::Running(_), TerminalIntent::Cancelled)
            | (Self::Cancelling(_), TerminalIntent::Completed)
            | (Self::Cancelling(_), TerminalIntent::Paused(_))
            | (Self::Cancelling(_), TerminalIntent::Failed { .. }) => {
                return Err(QuantumRunError::InvalidOperation);
            }
            (_, TerminalIntent::Failed { code }) => validate_reason(code)?,
            (_, TerminalIntent::OutcomeUnknown { reason }) => validate_reason(reason)?,
            _ => {}
        }
        Ok(PendingQuantumTerminal {
            state: PendingTerminalState::Prepared {
                authority: self,
                intent,
            },
        })
    }
}

impl PendingQuantumTerminal {
    fn begin(&mut self) -> RunResult<()> {
        self.state = match std::mem::replace(&mut self.state, PendingTerminalState::Exhausted) {
            PendingTerminalState::Prepared { authority, intent } => {
                PendingTerminalState::Indeterminate { authority, intent }
            }
            state => {
                self.state = state;
                return Err(QuantumRunError::StaleCapability);
            }
        };
        Ok(())
    }

    fn pending(&self) -> RunResult<(&TerminalAuthority, &TerminalIntent)> {
        match &self.state {
            PendingTerminalState::Prepared { authority, intent }
            | PendingTerminalState::Indeterminate { authority, intent } => Ok((authority, intent)),
            PendingTerminalState::Resolved(_) | PendingTerminalState::Exhausted => {
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    fn take_pending(&mut self) -> RunResult<(TerminalAuthority, TerminalIntent)> {
        match std::mem::replace(&mut self.state, PendingTerminalState::Exhausted) {
            PendingTerminalState::Prepared { authority, intent }
            | PendingTerminalState::Indeterminate { authority, intent } => Ok((authority, intent)),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }

    pub(crate) fn finish(&mut self) -> RunResult<TerminalCommitResolution> {
        match std::mem::replace(&mut self.state, PendingTerminalState::Exhausted) {
            PendingTerminalState::Resolved(resolution) => Ok(resolution),
            state => {
                self.state = state;
                Err(QuantumRunError::StaleCapability)
            }
        }
    }
}

#[derive(Debug)]
pub enum ClaimDecision {
    Claimed(AttemptClaim),
    Replay(QuantumAttempt),
    Closed(QuantumRun),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelReason {
    Operator,
    EventBudgetExhausted,
    ObservationQueueSaturated,
    EventPersistenceFailed,
}

impl CancelReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::EventBudgetExhausted => "event_budget_exhausted",
            Self::ObservationQueueSaturated => "observation_queue_saturated",
            Self::EventPersistenceFailed => "event_persistence_failed",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct QuantumObservationOrdinal(NonZeroU32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToolPhase {
    Started,
    Finished,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DurableGraphOutcome {
    Completed,
    Failed,
    Interrupted,
}

impl DurableGraphOutcome {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct DurableQuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct DurableQuestion {
    pub id: String,
    pub question: String,
    pub header: String,
    pub options: Vec<DurableQuestionOption>,
    pub multi_select: bool,
    pub allow_other: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DurableQuantumObservation {
    AssistantText {
        text: String,
        truncated: bool,
    },
    ToolLifecycle {
        call_id_sha256: Sha256Digest,
        tool_name: Option<String>,
        phase: ToolPhase,
        text: Option<String>,
        truncated: bool,
    },
    Interrupted {
        count: u32,
        questions: Vec<DurableQuestion>,
        pause_code: Option<String>,
        pause_detail: Option<String>,
    },
    Subagent {
        event: String,
        agent: String,
        text: Option<String>,
        tool_name: Option<String>,
        tool_args: Option<String>,
        status: Option<String>,
        truncated: bool,
    },
    Budget {
        kind: String,
        spent_usd: String,
        cap_usd: String,
        used_pct: String,
    },
    GraphStopped {
        outcome: DurableGraphOutcome,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuantumEvent {
    pub run_id: QuantumRunId,
    pub sequence: u64,
    pub attempt_id: QuantumAttemptId,
    pub kind: QuantumEventKind,
    pub payload: Value,
    pub created_at: String,
}

pub(crate) struct DurableQuantumRequestReplay {
    pub run: QuantumRun,
    pub attempt: QuantumAttempt,
    pub terminal_event: QuantumEvent,
    pub checkpoint: Option<QuantumCheckpointReceipt>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventPage {
    pub events: Vec<QuantumEvent>,
    pub next_after: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecoveryReport {
    pub failed_before_dispatch: u64,
    pub outcome_unknown: u64,
}

#[derive(Debug)]
pub(crate) enum ObservationCommitResolution {
    Absent(DispatchedAttempt),
    Recorded(DispatchedAttempt),
    CancelRequested(CancelRequestedAttempt),
}

#[derive(Debug)]
enum PendingObservationState {
    Prepared {
        dispatch: DispatchedAttempt,
        ordinal: QuantumObservationOrdinal,
        payload: Value,
        request_sha256: Sha256Digest,
    },
    Indeterminate {
        dispatch: DispatchedAttempt,
        ordinal: QuantumObservationOrdinal,
        payload: Value,
        request_sha256: Sha256Digest,
    },
    Resolved(ObservationCommitResolution),
    Exhausted,
}

#[derive(Debug)]
pub(crate) struct PendingQuantumObservation {
    state: PendingObservationState,
}

#[derive(Debug)]
pub enum QuantumRunError {
    Store(WorkStoreError),
    MissingRun,
    GraphConflict,
    InvalidOperation,
    ActiveAttempt,
    StaleRevision,
    StaleCapability,
    RequestConflict,
    EventBudgetExhausted,
    CheckpointConflict,
}

impl fmt::Display for QuantumRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(formatter, "{error}"),
            Self::MissingRun => formatter.write_str("quantum run is missing"),
            Self::GraphConflict => formatter.write_str("quantum graph pin conflicts"),
            Self::InvalidOperation => formatter.write_str("quantum operation is invalid for state"),
            Self::ActiveAttempt => formatter.write_str("quantum run already has an active attempt"),
            Self::StaleRevision => formatter.write_str("quantum run revision is stale"),
            Self::StaleCapability => formatter.write_str("quantum attempt capability is stale"),
            Self::RequestConflict => formatter.write_str("quantum request ID has different bytes"),
            Self::EventBudgetExhausted => formatter.write_str("quantum event budget is exhausted"),
            Self::CheckpointConflict => formatter.write_str("quantum checkpoint conflicts"),
        }
    }
}

impl std::error::Error for QuantumRunError {}

impl From<WorkStoreError> for QuantumRunError {
    fn from(error: WorkStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<sqlx::Error> for QuantumRunError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

type RunResult<T> = std::result::Result<T, QuantumRunError>;

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_sha256(value: &[u8]) -> String {
    Sha256::digest(value)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn canonical_json(value: &Value, max_bytes: usize) -> Result<(String, String)> {
    let text = crate::evidence_chain::canonical_json(value)
        .map_err(|_| WorkStoreError::InvalidInput("invalid quantum JSON payload"))?;
    if text.len() > max_bytes {
        return Err(WorkStoreError::InvalidInput(
            "quantum JSON payload exceeds its bound",
        ));
    }
    let digest = hex_sha256(text.as_bytes());
    Ok((text, digest))
}

fn durable_observation_payload(observation: DurableQuantumObservation) -> RunResult<Value> {
    let payload = match observation {
        DurableQuantumObservation::AssistantText { text, truncated } => {
            json!({"kind": "assistant_text", "body": {"text": text, "truncated": truncated}})
        }
        DurableQuantumObservation::ToolLifecycle {
            call_id_sha256,
            tool_name,
            phase,
            text,
            truncated,
        } => {
            if tool_name.as_ref().is_some_and(|name| {
                name.is_empty() || name.len() > 128 || name.chars().any(char::is_control)
            }) {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                    "invalid quantum tool name",
                )));
            }
            let phase = match phase {
                ToolPhase::Started => "started",
                ToolPhase::Finished => "finished",
                ToolPhase::Failed => "failed",
            };
            json!({"kind": "tool_lifecycle", "body": {
                "call_id_sha256": call_id_sha256.as_str(),
                "tool_name": tool_name,
                "phase": phase,
                "text": text,
                "truncated": truncated,
            }})
        }
        DurableQuantumObservation::Interrupted {
            count,
            questions,
            pause_code,
            pause_detail,
        } => {
            json!({"kind": "interrupted", "body": {
                "count": count,
                "questions": questions,
                "pause_code": pause_code,
                "pause_detail": pause_detail,
            }})
        }
        DurableQuantumObservation::Subagent {
            event,
            agent,
            text,
            tool_name,
            tool_args,
            status,
            truncated,
        } => {
            if !matches!(
                event.as_str(),
                "subagent_start"
                    | "subagent_message"
                    | "subagent_tool_call"
                    | "subagent_tool_result"
                    | "subagent_end"
            ) || agent.is_empty()
                || agent.len() > 128
                || agent.chars().any(char::is_control)
            {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                    "invalid quantum subagent event",
                )));
            }
            json!({"kind": "subagent", "body": {
                "event": event,
                "agent": agent,
                "text": text,
                "tool_name": tool_name,
                "tool_args": tool_args,
                "status": status,
                "truncated": truncated,
            }})
        }
        DurableQuantumObservation::Budget {
            kind,
            spent_usd,
            cap_usd,
            used_pct,
        } => {
            if !matches!(
                kind.as_str(),
                "budget_usage" | "budget_warning" | "budget_exceeded"
            ) {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                    "invalid quantum budget kind",
                )));
            }
            json!({"kind": "budget", "body": {
                "type": kind,
                "spent_usd": spent_usd,
                "cap_usd": cap_usd,
                "used_pct": used_pct,
            }})
        }
        DurableQuantumObservation::GraphStopped { outcome } => {
            json!({"kind": "graph_stopped", "body": {"outcome": outcome.as_str()}})
        }
    };
    canonical_json(&payload, MAX_OBSERVATION_BYTES)?;
    Ok(payload)
}

fn claim_token() -> [u8; 32] {
    let mut token = [0u8; 32];
    token[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    token[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    token
}

fn nonnegative_u64(value: i64, label: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| WorkStoreError::InvalidStoredState(format!("invalid {label}")))
}

fn run_from_row(row: &SqliteRow) -> Result<QuantumRun> {
    let checkpoint_namespace: Option<String> = row.try_get("resume_checkpoint_namespace")?;
    let checkpoint_id: Option<String> = row.try_get("resume_checkpoint_id")?;
    let resume_checkpoint = match (checkpoint_namespace, checkpoint_id) {
        (None, None) => None,
        (Some(namespace), Some(id)) => Some((namespace, id)),
        _ => {
            return Err(WorkStoreError::InvalidStoredState(
                "partial resume checkpoint identity".into(),
            ));
        }
    };
    let state = QuantumRunState::parse(&row.try_get::<String, _>("state")?)?;
    if (state == QuantumRunState::Paused) != resume_checkpoint.is_some() {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum resume checkpoint is not quiescent".into(),
        ));
    }
    let active_attempt_id = row
        .try_get::<Option<String>, _>("active_attempt_id")?
        .map(|value| value.parse())
        .transpose()?;
    if matches!(
        state,
        QuantumRunState::Claimed | QuantumRunState::Running | QuantumRunState::CancelRequested
    ) != active_attempt_id.is_some()
    {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum run active attempt mismatch".into(),
        ));
    }
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    let created = stored_timestamp(&created_at, "quantum run creation timestamp")?;
    let updated = stored_timestamp(&updated_at, "quantum run update timestamp")?;
    if updated < created {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum run timestamp order is invalid".into(),
        ));
    }
    Ok(QuantumRun {
        id: row.try_get::<String, _>("id")?.parse()?,
        work_id: row.try_get::<String, _>("work_id")?.parse()?,
        intent_id: row.try_get("intent_id")?,
        binding_digest: row.try_get("binding_digest")?,
        runtime_generation: row.try_get("runtime_generation")?,
        checkpoint_thread_id: canonical_stored_uuid(
            &row.try_get::<String, _>("checkpoint_thread_id")?,
            "checkpoint thread ID",
        )?,
        graph: StoredGraphPin::parse(
            &row.try_get::<String, _>("graph_id")?,
            &row.try_get::<String, _>("graph_revision_sha256")?,
        )?,
        state,
        active_attempt_id,
        latest_attempt_ordinal: nonnegative_u64(
            row.try_get("latest_attempt_ordinal")?,
            "latest quantum attempt ordinal",
        )?,
        next_event_sequence: nonnegative_u64(
            row.try_get("next_event_sequence")?,
            "next quantum event sequence",
        )?,
        resume_checkpoint,
        revision: nonnegative_u64(row.try_get("revision")?, "quantum run revision")?,
        created_at,
        updated_at,
    })
}

fn attempt_from_row(row: &SqliteRow) -> Result<QuantumAttempt> {
    let checkpoint_namespace: Option<String> = row.try_get("resume_checkpoint_namespace")?;
    let checkpoint_id: Option<String> = row.try_get("resume_checkpoint_id")?;
    let resume_checkpoint = match (checkpoint_namespace, checkpoint_id) {
        (None, None) => None,
        (Some(namespace), Some(id)) => Some((namespace, id)),
        _ => {
            return Err(WorkStoreError::InvalidStoredState(
                "partial attempt resume checkpoint".into(),
            ));
        }
    };
    let state = QuantumAttemptState::parse(&row.try_get::<String, _>("state")?)?;
    let claimed_at: String = row.try_get("claimed_at")?;
    let dispatched_at: Option<String> = row.try_get("dispatched_at")?;
    let finished_at: Option<String> = row.try_get("finished_at")?;
    let claimed = stored_timestamp(&claimed_at, "quantum attempt claim timestamp")?;
    let dispatched = dispatched_at
        .as_deref()
        .map(|value| stored_timestamp(value, "quantum attempt dispatch timestamp"))
        .transpose()?;
    let finished = finished_at
        .as_deref()
        .map(|value| stored_timestamp(value, "quantum attempt finish timestamp"))
        .transpose()?;
    let expects_dispatch = !matches!(
        state,
        QuantumAttemptState::Claimed | QuantumAttemptState::FailedBeforeDispatch
    );
    let expects_finish = matches!(
        state,
        QuantumAttemptState::FailedBeforeDispatch
            | QuantumAttemptState::Completed
            | QuantumAttemptState::Paused
            | QuantumAttemptState::FailedAfterDispatch
            | QuantumAttemptState::Cancelled
            | QuantumAttemptState::OutcomeUnknown
    );
    if expects_dispatch != dispatched.is_some()
        || expects_finish != finished.is_some()
        || dispatched.is_some_and(|value| value < claimed)
        || finished.is_some_and(|value| value < dispatched.unwrap_or(claimed))
    {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum attempt timestamp state is invalid".into(),
        ));
    }
    let operation = QuantumAttemptOperation::parse(&row.try_get::<String, _>("operation")?)?;
    let resume_value_sha256 = row
        .try_get::<Option<String>, _>("resume_value_sha256")?
        .map(|value| {
            Sha256Digest::parse(&value).map_err(|_| {
                WorkStoreError::InvalidStoredState("invalid resume value digest".into())
            })
        })
        .transpose()?;
    if operation != QuantumAttemptOperation::Resume && resume_value_sha256.is_some() {
        return Err(WorkStoreError::InvalidStoredState(
            "non-resume quantum attempt has a resume value".into(),
        ));
    }
    Ok(QuantumAttempt {
        id: row.try_get::<String, _>("id")?.parse()?,
        run_id: row.try_get::<String, _>("run_id")?.parse()?,
        ordinal: nonnegative_u64(row.try_get("ordinal")?, "quantum attempt ordinal")?,
        operation,
        request_id: row.try_get::<String, _>("request_id")?.parse()?,
        request_sha256: Sha256Digest::parse(&row.try_get::<String, _>("request_sha256")?).map_err(
            |_| WorkStoreError::InvalidStoredState("invalid quantum request digest".into()),
        )?,
        owner_process_id: row.try_get::<String, _>("owner_process_id")?.parse()?,
        resume_checkpoint,
        resume_value_sha256,
        state,
        claimed_at,
        dispatched_at,
        finished_at,
    })
}

fn canonical_stored_uuid(value: &str, label: &str) -> Result<String> {
    let parsed = Uuid::parse_str(value)
        .map_err(|_| WorkStoreError::InvalidStoredState(format!("invalid {label}")))?;
    if parsed.to_string() != value {
        return Err(WorkStoreError::InvalidStoredState(format!(
            "invalid {label}"
        )));
    }
    Ok(value.to_owned())
}

fn stored_timestamp(value: &str, label: &str) -> Result<chrono::DateTime<chrono::FixedOffset>> {
    let parsed = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|_| WorkStoreError::InvalidStoredState(format!("invalid {label}")))?;
    if parsed.offset().local_minus_utc() != 0 || parsed.to_rfc3339() != value {
        return Err(WorkStoreError::InvalidStoredState(format!(
            "non-canonical {label}"
        )));
    }
    Ok(parsed)
}

fn request_digest_components(
    operation: QuantumAttemptOperation,
    resume_checkpoint: Option<(&str, &str)>,
    resume_value_sha256: Option<&Sha256Digest>,
    input: &Sha256Digest,
) -> RunResult<Sha256Digest> {
    let mut hasher = Sha256::new();
    match operation {
        QuantumAttemptOperation::Start => hasher.update(b"start\0"),
        QuantumAttemptOperation::Retry => hasher.update(b"retry\0"),
        QuantumAttemptOperation::Resume => {
            let (namespace, checkpoint_id) =
                resume_checkpoint.ok_or(QuantumRunError::CheckpointConflict)?;
            hasher.update(b"resume\0");
            hasher.update(namespace.as_bytes());
            hasher.update([0]);
            hasher.update(checkpoint_id.as_bytes());
            hasher.update([0]);
            if let Some(value) = resume_value_sha256 {
                hasher.update(value.as_str().as_bytes());
            }
        }
    }
    hasher.update([0]);
    hasher.update(input.as_str().as_bytes());
    Ok(Sha256Digest(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    ))
}

fn request_digest(operation: &ClaimOperation<'_>, input: &Sha256Digest) -> Sha256Digest {
    let (operation, checkpoint, resume_value_sha256) = match operation {
        ClaimOperation::Start => (QuantumAttemptOperation::Start, None, None),
        ClaimOperation::Retry => (QuantumAttemptOperation::Retry, None, None),
        ClaimOperation::VerifiedResume {
            checkpoint,
            resume_value_sha256,
            ..
        } => (
            QuantumAttemptOperation::Resume,
            Some((
                checkpoint.checkpoint_namespace.as_str(),
                checkpoint.checkpoint_id.as_str(),
            )),
            *resume_value_sha256,
        ),
    };
    request_digest_components(operation, checkpoint, resume_value_sha256, input)
        .expect("verified resume claims always contain checkpoint coordinates")
}

fn validate_replay_request(
    attempt: &QuantumAttempt,
    input_sha256: &Sha256Digest,
    operation: QuantumAttemptOperation,
    resume_value_sha256: Option<&Sha256Digest>,
) -> RunResult<()> {
    if attempt.operation != operation || attempt.resume_value_sha256.as_ref() != resume_value_sha256
    {
        return Err(QuantumRunError::RequestConflict);
    }
    let checkpoint = attempt
        .resume_checkpoint
        .as_ref()
        .map(|(namespace, checkpoint_id)| (namespace.as_str(), checkpoint_id.as_str()));
    let expected = request_digest_components(
        attempt.operation,
        checkpoint,
        attempt.resume_value_sha256.as_ref(),
        input_sha256,
    )?;
    if attempt.request_sha256 != expected {
        return Err(QuantumRunError::RequestConflict);
    }
    Ok(())
}

fn operation_parts<'a>(
    operation: &'a ClaimOperation<'a>,
) -> (
    &'static str,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a Sha256Digest>,
) {
    match operation {
        ClaimOperation::Start => ("start", None, None, None),
        ClaimOperation::Retry => ("retry", None, None, None),
        ClaimOperation::VerifiedResume {
            checkpoint,
            resume_value_sha256,
            ..
        } => (
            "resume",
            Some(&checkpoint.checkpoint_namespace),
            Some(&checkpoint.checkpoint_id),
            *resume_value_sha256,
        ),
    }
}

pub(super) async fn load_run(
    transaction: &mut Transaction<'_, Sqlite>,
    run_id: &QuantumRunId,
) -> RunResult<QuantumRun> {
    let row = sqlx::query(
        "SELECT id, work_id, intent_id, binding_digest, runtime_generation, \
         checkpoint_thread_id, graph_id, graph_revision_sha256, state, active_attempt_id, \
         latest_attempt_ordinal, next_event_sequence, resume_checkpoint_namespace, \
         resume_checkpoint_id, revision, created_at, updated_at \
         FROM quantum_runs WHERE id = ?",
    )
    .bind(run_id.to_string())
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::MissingRun)?;
    run_from_row(&row).map_err(Into::into)
}

async fn append_event(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    attempt_id: &QuantumAttemptId,
    kind: QuantumEventKind,
    payload: Value,
    now: &str,
) -> RunResult<()> {
    let sequence = i64::try_from(run.next_event_sequence)
        .map_err(|_| QuantumRunError::EventBudgetExhausted)?;
    if !(1..=FINAL_RESERVED_EVENT_SEQUENCE).contains(&sequence) {
        return Err(QuantumRunError::EventBudgetExhausted);
    }
    let (payload_json, payload_sha256) = canonical_json(&payload, MAX_OBSERVATION_BYTES)?;
    sqlx::query(
        "INSERT INTO quantum_run_events \
         (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(run.id.to_string())
    .bind(sequence)
    .bind(attempt_id.to_string())
    .bind(kind.as_str())
    .bind(payload_json)
    .bind(payload_sha256)
    .bind(now)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

fn validate_reason(value: &str) -> RunResult<()> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
            "invalid quantum outcome reason",
        )))
    } else {
        Ok(())
    }
}

fn validate_stored_checkpoint_component(value: &str, label: &str) -> Result<()> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        Err(WorkStoreError::InvalidStoredState(format!(
            "invalid stored {label}"
        )))
    } else {
        Ok(())
    }
}

async fn update_active_run(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    attempt_id: &QuantumAttemptId,
    state: QuantumRunState,
    clear_active: bool,
    resume_checkpoint: Option<(&str, &str)>,
    now: &str,
) -> RunResult<()> {
    let changed = sqlx::query(
        "UPDATE quantum_runs SET state = ?, active_attempt_id = CASE WHEN ? THEN NULL ELSE active_attempt_id END, \
         resume_checkpoint_namespace = ?, resume_checkpoint_id = ?, \
         next_event_sequence = next_event_sequence + 1, revision = revision + 1, updated_at = ? \
         WHERE id = ? AND revision = ? AND active_attempt_id = ?",
    )
    .bind(state.as_str())
    .bind(clear_active)
    .bind(resume_checkpoint.map(|checkpoint| checkpoint.0))
    .bind(resume_checkpoint.map(|checkpoint| checkpoint.1))
    .bind(now)
    .bind(run.id.to_string())
    .bind(i64::try_from(run.revision).map_err(|_| QuantumRunError::StaleRevision)?)
    .bind(attempt_id.to_string())
    .execute(&mut **transaction)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(QuantumRunError::StaleCapability);
    }
    Ok(())
}

pub(super) async fn validate_dispatch_capability(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    dispatch: &DispatchedAttempt,
) -> RunResult<()> {
    if run.revision != dispatch.revision
        || run.state != QuantumRunState::Running
        || run.active_attempt_id.as_ref() != Some(&dispatch.attempt_id)
    {
        return Err(QuantumRunError::StaleCapability);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quantum_run_attempts WHERE id = ? AND run_id = ? \
         AND state = 'dispatched' AND claim_token_sha256 = ?",
    )
    .bind(dispatch.attempt_id.to_string())
    .bind(dispatch.run_id.to_string())
    .bind(hex_sha256(&dispatch.token))
    .fetch_one(&mut **transaction)
    .await?;
    if count != 1 {
        return Err(QuantumRunError::StaleCapability);
    }
    Ok(())
}

async fn validate_cancel_capability(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    cancel: &CancelRequestedAttempt,
) -> RunResult<()> {
    if run.revision != cancel.revision
        || run.state != QuantumRunState::CancelRequested
        || run.active_attempt_id.as_ref() != Some(&cancel.attempt_id)
    {
        return Err(QuantumRunError::StaleCapability);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quantum_run_attempts WHERE id = ? AND run_id = ? \
         AND state = 'cancel_requested' AND claim_token_sha256 = ?",
    )
    .bind(cancel.attempt_id.to_string())
    .bind(cancel.run_id.to_string())
    .bind(hex_sha256(&cancel.token))
    .fetch_one(&mut **transaction)
    .await?;
    if count != 1 {
        return Err(QuantumRunError::StaleCapability);
    }
    Ok(())
}

struct FinishedDispatch<'a> {
    attempt_state: QuantumAttemptState,
    run_state: QuantumRunState,
    event_kind: QuantumEventKind,
    payload: Value,
    resume_checkpoint: Option<(&'a str, &'a str)>,
    now: &'a str,
}

async fn finish_dispatched_attempt(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    dispatch: &DispatchedAttempt,
    finished: FinishedDispatch<'_>,
) -> RunResult<()> {
    if run.next_event_sequence > u64::try_from(FIRST_RESERVED_EVENT_SEQUENCE).unwrap() {
        return Err(QuantumRunError::EventBudgetExhausted);
    }
    let changed = sqlx::query(
        "UPDATE quantum_run_attempts SET state = ?, finished_at = ? \
         WHERE id = ? AND run_id = ? AND state = 'dispatched' AND claim_token_sha256 = ?",
    )
    .bind(finished.attempt_state.as_str())
    .bind(finished.now)
    .bind(dispatch.attempt_id.to_string())
    .bind(dispatch.run_id.to_string())
    .bind(hex_sha256(&dispatch.token))
    .execute(&mut **transaction)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(QuantumRunError::StaleCapability);
    }
    append_event(
        transaction,
        run,
        &dispatch.attempt_id,
        finished.event_kind,
        finished.payload,
        finished.now,
    )
    .await?;
    update_active_run(
        transaction,
        run,
        &dispatch.attempt_id,
        finished.run_state,
        true,
        finished.resume_checkpoint,
        finished.now,
    )
    .await
}

async fn finish_cancel_requested_attempt(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
    cancel: &CancelRequestedAttempt,
    finished: FinishedDispatch<'_>,
) -> RunResult<()> {
    let changed = sqlx::query(
        "UPDATE quantum_run_attempts SET state = ?, finished_at = ? \
         WHERE id = ? AND run_id = ? AND state = 'cancel_requested' \
         AND claim_token_sha256 = ?",
    )
    .bind(finished.attempt_state.as_str())
    .bind(finished.now)
    .bind(cancel.attempt_id.to_string())
    .bind(cancel.run_id.to_string())
    .bind(hex_sha256(&cancel.token))
    .execute(&mut **transaction)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(QuantumRunError::StaleCapability);
    }
    append_event(
        transaction,
        run,
        &cancel.attempt_id,
        finished.event_kind,
        finished.payload,
        finished.now,
    )
    .await?;
    update_active_run(
        transaction,
        run,
        &cancel.attempt_id,
        finished.run_state,
        true,
        None,
        finished.now,
    )
    .await
}

pub(super) async fn load_checkpoint(
    transaction: &mut Transaction<'_, Sqlite>,
    run_id: &QuantumRunId,
    checkpoint_namespace: &str,
    checkpoint_id: &str,
) -> RunResult<QuantumCheckpointReceipt> {
    let row = sqlx::query(
        "SELECT run_id, checkpoint_namespace, checkpoint_id, attempt_id, \
         parent_checkpoint_namespace, parent_checkpoint_id, saver_kind, checkpoint_map_json, \
         checkpoint_config_sha256, metadata_sha256, observed_event_sequence, attached_at \
         FROM quantum_run_checkpoints WHERE run_id = ? AND checkpoint_namespace = ? \
         AND checkpoint_id = ?",
    )
    .bind(run_id.to_string())
    .bind(checkpoint_namespace)
    .bind(checkpoint_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::CheckpointConflict)?;
    let receipt = checkpoint_from_row(&row)?;
    let run = load_run(transaction, run_id).await?;
    validate_stored_checkpoint(&run, &receipt)?;
    let observed = sqlx::query(
        "SELECT attempt_id, created_at FROM quantum_run_events WHERE run_id = ? AND sequence = ?",
    )
    .bind(run_id.to_string())
    .bind(
        i64::try_from(receipt.observed_event_sequence)
            .map_err(|_| QuantumRunError::CheckpointConflict)?,
    )
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(QuantumRunError::CheckpointConflict)?;
    if observed.try_get::<String, _>("attempt_id")? != receipt.attempt_id.to_string()
        || stored_timestamp(&receipt.attached_at, "checkpoint attachment timestamp")?
            < stored_timestamp(
                &observed.try_get::<String, _>("created_at")?,
                "checkpoint observed event timestamp",
            )?
    {
        return Err(QuantumRunError::CheckpointConflict);
    }
    Ok(receipt)
}

fn checkpoint_from_row(row: &SqliteRow) -> Result<QuantumCheckpointReceipt> {
    let parent_namespace: Option<String> = row.try_get("parent_checkpoint_namespace")?;
    let parent_id: Option<String> = row.try_get("parent_checkpoint_id")?;
    let parent = match (parent_namespace, parent_id) {
        (None, None) => None,
        (Some(namespace), Some(id)) => Some((namespace, id)),
        _ => {
            return Err(WorkStoreError::InvalidStoredState(
                "partial parent checkpoint identity".into(),
            ));
        }
    };
    let checkpoint_namespace: String = row.try_get("checkpoint_namespace")?;
    let checkpoint_id: String = row.try_get("checkpoint_id")?;
    validate_stored_checkpoint_component(&checkpoint_namespace, "checkpoint namespace")?;
    validate_stored_checkpoint_component(&checkpoint_id, "checkpoint ID")?;
    if let Some((namespace, id)) = &parent {
        validate_stored_checkpoint_component(namespace, "parent checkpoint namespace")?;
        validate_stored_checkpoint_component(id, "parent checkpoint ID")?;
    }
    let checkpoint_map_json: String = row.try_get("checkpoint_map_json")?;
    let parsed: Value = serde_json::from_str(&checkpoint_map_json).map_err(|_| {
        WorkStoreError::InvalidStoredState("invalid checkpoint configuration JSON".into())
    })?;
    let (canonical, _) = canonical_json(&parsed, MAX_CHECKPOINT_MAP_BYTES).map_err(|_| {
        WorkStoreError::InvalidStoredState("invalid checkpoint configuration".into())
    })?;
    let stored_digest: String = row.try_get("checkpoint_config_sha256")?;
    if canonical != checkpoint_map_json {
        return Err(WorkStoreError::InvalidStoredState(
            "checkpoint configuration is not canonical".into(),
        ));
    }
    Ok(QuantumCheckpointReceipt {
        run_id: row.try_get::<String, _>("run_id")?.parse()?,
        checkpoint_namespace,
        checkpoint_id,
        attempt_id: row.try_get::<String, _>("attempt_id")?.parse()?,
        parent,
        saver_kind: row.try_get("saver_kind")?,
        checkpoint_map_json,
        checkpoint_config_sha256: Sha256Digest::parse(&stored_digest).map_err(|_| {
            WorkStoreError::InvalidStoredState("invalid checkpoint configuration hash".into())
        })?,
        metadata_sha256: Sha256Digest::parse(&row.try_get::<String, _>("metadata_sha256")?)
            .map_err(|_| {
                WorkStoreError::InvalidStoredState("invalid checkpoint metadata hash".into())
            })?,
        observed_event_sequence: nonnegative_u64(
            row.try_get("observed_event_sequence")?,
            "checkpoint observed event sequence",
        )?,
        attached_at: {
            let value: String = row.try_get("attached_at")?;
            stored_timestamp(&value, "checkpoint attachment timestamp")?;
            value
        },
    })
}

pub(super) fn checkpoint_config_digest(
    run: &QuantumRun,
    checkpoint_namespace: &str,
    checkpoint_id: &str,
    checkpoint_map_json: &str,
) -> Sha256Digest {
    let mut hasher = Sha256::new();
    for value in [
        run.checkpoint_thread_id.as_str(),
        run.graph.graph_id(),
        run.graph.revision_sha256().as_str(),
        checkpoint_namespace,
        checkpoint_id,
        checkpoint_map_json,
    ] {
        hasher.update(value.as_bytes());
        hasher.update([0]);
    }
    Sha256Digest(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn validate_stored_checkpoint(
    run: &QuantumRun,
    receipt: &QuantumCheckpointReceipt,
) -> RunResult<()> {
    if receipt.run_id != run.id {
        return Err(QuantumRunError::CheckpointConflict);
    }
    let map: Value = serde_json::from_str(&receipt.checkpoint_map_json)
        .map_err(|_| QuantumRunError::CheckpointConflict)?;
    let configurable = map
        .get("configurable")
        .and_then(Value::as_object)
        .ok_or(QuantumRunError::CheckpointConflict)?;
    if configurable.get("thread_id").and_then(Value::as_str)
        != Some(run.checkpoint_thread_id.as_str())
        || configurable.get("checkpoint_ns").and_then(Value::as_str)
            != Some(receipt.checkpoint_namespace.as_str())
        || configurable.get("checkpoint_id").and_then(Value::as_str)
            != Some(receipt.checkpoint_id.as_str())
        || checkpoint_config_digest(
            run,
            &receipt.checkpoint_namespace,
            &receipt.checkpoint_id,
            &receipt.checkpoint_map_json,
        ) != receipt.checkpoint_config_sha256
    {
        return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
            "checkpoint configuration does not match its run".into(),
        )));
    }
    Ok(())
}

fn event_from_row(row: &SqliteRow) -> Result<QuantumEvent> {
    let payload_json: String = row.try_get("payload_json")?;
    let payload: Value = serde_json::from_str(&payload_json)
        .map_err(|_| WorkStoreError::InvalidStoredState("invalid quantum event JSON".into()))?;
    let (canonical, digest) = canonical_json(&payload, MAX_OBSERVATION_BYTES)
        .map_err(|_| WorkStoreError::InvalidStoredState("invalid quantum event payload".into()))?;
    if canonical != payload_json || digest != row.try_get::<String, _>("payload_sha256")? {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum event payload hash mismatch".into(),
        ));
    }
    let created_at: String = row.try_get("created_at")?;
    stored_timestamp(&created_at, "quantum event timestamp")?;
    Ok(QuantumEvent {
        run_id: row.try_get::<String, _>("run_id")?.parse()?,
        sequence: nonnegative_u64(row.try_get("sequence")?, "quantum event sequence")?,
        attempt_id: row
            .try_get::<Option<String>, _>("attempt_id")?
            .ok_or_else(|| {
                WorkStoreError::InvalidStoredState(
                    "quantum event is missing its attempt identity".into(),
                )
            })?
            .parse()?,
        kind: QuantumEventKind::parse(&row.try_get::<String, _>("kind")?)?,
        payload,
        created_at,
    })
}

fn validate_event_slot(event: &QuantumEvent) -> RunResult<()> {
    if event.sequence <= u64::try_from(LAST_ORDINARY_EVENT_SEQUENCE).unwrap() {
        if event.kind == QuantumEventKind::EventBudgetExhausted {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "event budget marker used an ordinary slot".into(),
            )));
        }
        return Ok(());
    }
    if event.sequence == u64::try_from(FIRST_RESERVED_EVENT_SEQUENCE).unwrap() {
        if matches!(
            event.kind,
            QuantumEventKind::EventBudgetExhausted
                | QuantumEventKind::CancelRequested
                | QuantumEventKind::AttemptCompleted
                | QuantumEventKind::AttemptFailed
                | QuantumEventKind::AttemptPaused
                | QuantumEventKind::AttemptCancelled
                | QuantumEventKind::OutcomeUnknown
                | QuantumEventKind::FailedBeforeDispatch
        ) {
            return Ok(());
        }
    } else if event.sequence == u64::try_from(FINAL_RESERVED_EVENT_SEQUENCE).unwrap()
        && matches!(
            event.kind,
            QuantumEventKind::AttemptCancelled | QuantumEventKind::OutcomeUnknown
        )
    {
        return Ok(());
    }
    Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
        "quantum reserved event slot is invalid".into(),
    )))
}

fn invalid_lifecycle(message: &str) -> WorkStoreError {
    WorkStoreError::InvalidStoredState(message.into())
}

fn take_lifecycle_event<'a>(
    events: &'a [QuantumEvent],
    index: &mut usize,
    expected: QuantumEventKind,
) -> Result<&'a QuantumEvent> {
    let event = events
        .get(*index)
        .ok_or_else(|| invalid_lifecycle("quantum attempt lifecycle is incomplete"))?;
    if event.kind != expected {
        return Err(invalid_lifecycle(
            "quantum attempt lifecycle order is invalid",
        ));
    }
    *index += 1;
    Ok(event)
}

fn validate_empty_event(event: &QuantumEvent) -> Result<()> {
    if event.payload != json!({}) {
        return Err(invalid_lifecycle("quantum lifecycle payload is invalid"));
    }
    Ok(())
}

fn validate_reason_event(event: &QuantumEvent, field: &str) -> Result<()> {
    let Some(object) = event.payload.as_object() else {
        return Err(invalid_lifecycle(
            "quantum lifecycle reason payload is invalid",
        ));
    };
    let Some(reason) = object.get(field).and_then(Value::as_str) else {
        return Err(invalid_lifecycle(
            "quantum lifecycle reason payload is invalid",
        ));
    };
    if object.len() != 1
        || reason.is_empty()
        || reason.len() > 256
        || reason.chars().any(char::is_control)
    {
        return Err(invalid_lifecycle(
            "quantum lifecycle reason payload is invalid",
        ));
    }
    Ok(())
}

fn validate_observation_event(event: &QuantumEvent) -> Result<()> {
    let Some(object) = event.payload.as_object() else {
        return Err(invalid_lifecycle("quantum observation payload is invalid"));
    };
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return Err(invalid_lifecycle("quantum observation payload is invalid"));
    };
    if object.len() != 2
        || !object.contains_key("body")
        || kind.is_empty()
        || kind.len() > 64
        || kind.chars().any(char::is_control)
    {
        return Err(invalid_lifecycle("quantum observation payload is invalid"));
    }
    Ok(())
}

fn take_cancel_marker<'a>(
    events: &'a [QuantumEvent],
    index: &mut usize,
) -> Result<&'a QuantumEvent> {
    let event = events
        .get(*index)
        .ok_or_else(|| invalid_lifecycle("quantum cancellation lifecycle is incomplete"))?;
    match event.kind {
        QuantumEventKind::CancelRequested => {
            validate_reason_event(event, "reason")?;
            let reason = event.payload["reason"].as_str().unwrap();
            if !matches!(
                reason,
                "operator"
                    | "event_budget_exhausted"
                    | "observation_queue_saturated"
                    | "event_persistence_failed"
            ) {
                return Err(invalid_lifecycle("quantum cancellation reason is invalid"));
            }
        }
        QuantumEventKind::EventBudgetExhausted => validate_empty_event(event)?,
        _ => {
            return Err(invalid_lifecycle(
                "quantum cancellation lifecycle is invalid",
            ));
        }
    }
    *index += 1;
    Ok(event)
}

enum AttemptSuccessor {
    Retry,
    Resume((String, String)),
    Forbidden,
}

fn validate_attempt_lifecycle(
    run: &QuantumRun,
    attempt: &QuantumAttempt,
    events: &[QuantumEvent],
    is_latest: bool,
) -> Result<AttemptSuccessor> {
    let mut index = 0;
    let claimed = take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptClaimed)?;
    if claimed.payload
        != json!({
            "operation": attempt.operation.as_str(),
            "ordinal": attempt.ordinal,
        })
        || claimed.created_at != attempt.claimed_at
    {
        return Err(invalid_lifecycle(
            "quantum claim event does not match its attempt",
        ));
    }

    if attempt.state == QuantumAttemptState::Claimed {
        if index != events.len() {
            return Err(invalid_lifecycle(
                "claimed quantum attempt has extra events",
            ));
        }
        return Ok(AttemptSuccessor::Forbidden);
    }
    if attempt.state == QuantumAttemptState::FailedBeforeDispatch {
        let failed =
            take_lifecycle_event(events, &mut index, QuantumEventKind::FailedBeforeDispatch)?;
        validate_reason_event(failed, "reason")?;
        if Some(failed.created_at.as_str()) != attempt.finished_at.as_deref() {
            return Err(invalid_lifecycle(
                "quantum failure timestamp does not match its attempt",
            ));
        }
        let closed = if index < events.len() {
            let unknown =
                take_lifecycle_event(events, &mut index, QuantumEventKind::OutcomeUnknown)?;
            validate_reason_event(unknown, "reason")?;
            if !is_latest || run.state != QuantumRunState::OutcomeUnknown {
                return Err(invalid_lifecycle("quantum pre-dispatch close is invalid"));
            }
            true
        } else {
            false
        };
        if index != events.len() {
            return Err(invalid_lifecycle(
                "quantum pre-dispatch lifecycle has extra events",
            ));
        }
        return Ok(if closed {
            AttemptSuccessor::Forbidden
        } else if attempt.operation == QuantumAttemptOperation::Resume {
            AttemptSuccessor::Resume(
                attempt.resume_checkpoint.clone().ok_or_else(|| {
                    invalid_lifecycle("resume failure lost its selected checkpoint")
                })?,
            )
        } else {
            AttemptSuccessor::Retry
        });
    }

    let dispatched = take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptDispatched)?;
    validate_empty_event(dispatched)?;
    if Some(dispatched.created_at.as_str()) != attempt.dispatched_at.as_deref() {
        return Err(invalid_lifecycle(
            "quantum dispatch timestamp does not match its attempt",
        ));
    }
    while events
        .get(index)
        .is_some_and(|event| event.kind == QuantumEventKind::Observation)
    {
        validate_observation_event(&events[index])?;
        index += 1;
    }

    let mut selected_checkpoint = None;
    let finished = match attempt.state {
        QuantumAttemptState::Dispatched => None,
        QuantumAttemptState::Completed => {
            let event =
                take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptCompleted)?;
            validate_empty_event(event)?;
            Some(event)
        }
        QuantumAttemptState::Paused => {
            let event = take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptPaused)?;
            let Some(payload) = event.payload.as_object() else {
                return Err(invalid_lifecycle("quantum pause payload is invalid"));
            };
            if payload.len() != 2
                || payload
                    .get("checkpoint_namespace")
                    .and_then(Value::as_str)
                    .is_none()
                || payload
                    .get("checkpoint_id")
                    .and_then(Value::as_str)
                    .is_none()
            {
                return Err(invalid_lifecycle("quantum pause payload is invalid"));
            }
            selected_checkpoint = Some((
                payload["checkpoint_namespace"].as_str().unwrap().to_owned(),
                payload["checkpoint_id"].as_str().unwrap().to_owned(),
            ));
            Some(event)
        }
        QuantumAttemptState::FailedAfterDispatch => {
            let event = take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptFailed)?;
            validate_reason_event(event, "code")?;
            Some(event)
        }
        QuantumAttemptState::CancelRequested => {
            take_cancel_marker(events, &mut index)?;
            None
        }
        QuantumAttemptState::Cancelled => {
            take_cancel_marker(events, &mut index)?;
            let event =
                take_lifecycle_event(events, &mut index, QuantumEventKind::AttemptCancelled)?;
            validate_empty_event(event)?;
            Some(event)
        }
        QuantumAttemptState::OutcomeUnknown => {
            if events.get(index).is_some_and(|event| {
                matches!(
                    event.kind,
                    QuantumEventKind::CancelRequested | QuantumEventKind::EventBudgetExhausted
                )
            }) {
                take_cancel_marker(events, &mut index)?;
            }
            let event = take_lifecycle_event(events, &mut index, QuantumEventKind::OutcomeUnknown)?;
            validate_reason_event(event, "reason")?;
            Some(event)
        }
        QuantumAttemptState::Claimed | QuantumAttemptState::FailedBeforeDispatch => unreachable!(),
    };
    if let Some(finished) = finished
        && Some(finished.created_at.as_str()) != attempt.finished_at.as_deref()
    {
        return Err(invalid_lifecycle(
            "quantum finish timestamp does not match its attempt",
        ));
    }
    let paused_closed = if attempt.state == QuantumAttemptState::Paused && index < events.len() {
        let unknown = take_lifecycle_event(events, &mut index, QuantumEventKind::OutcomeUnknown)?;
        validate_reason_event(unknown, "reason")?;
        if !is_latest || run.state != QuantumRunState::OutcomeUnknown {
            return Err(invalid_lifecycle("quantum paused close is invalid"));
        }
        true
    } else {
        false
    };
    if index != events.len() {
        return Err(invalid_lifecycle(
            "quantum attempt has events after its terminal state",
        ));
    }
    let successor = if attempt.state == QuantumAttemptState::Paused && !paused_closed {
        AttemptSuccessor::Resume(
            selected_checkpoint
                .ok_or_else(|| invalid_lifecycle("quantum pause checkpoint is missing"))?,
        )
    } else {
        AttemptSuccessor::Forbidden
    };
    Ok(successor)
}

pub(super) async fn verify_stored_quantum_ledger(
    transaction: &mut Transaction<'_, Sqlite>,
) -> Result<()> {
    let run_rows = sqlx::query(
        "SELECT id, work_id, intent_id, binding_digest, runtime_generation, checkpoint_thread_id, \
         graph_id, graph_revision_sha256, state, active_attempt_id, latest_attempt_ordinal, \
         next_event_sequence, resume_checkpoint_namespace, resume_checkpoint_id, revision, \
         created_at, updated_at FROM quantum_runs ORDER BY id",
    )
    .fetch_all(&mut **transaction)
    .await?;
    for row in run_rows {
        let run = run_from_row(&row)?;
        verify_quantum_run_ledger(transaction, &run).await?;
    }
    Ok(())
}

async fn verify_quantum_run_ledger(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &QuantumRun,
) -> Result<()> {
    let attempt_rows = sqlx::query(
        "SELECT id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             resume_checkpoint_namespace, resume_checkpoint_id, resume_value_sha256, state, \
             claimed_at, dispatched_at, finished_at FROM quantum_run_attempts \
             WHERE run_id = ? ORDER BY ordinal",
    )
    .bind(run.id.to_string())
    .fetch_all(&mut **transaction)
    .await?;
    let mut attempts = Vec::with_capacity(attempt_rows.len());
    for (index, attempt_row) in attempt_rows.iter().enumerate() {
        let attempt = attempt_from_row(attempt_row)?;
        if attempt.run_id != run.id || attempt.ordinal != u64::try_from(index + 1).unwrap() {
            return Err(WorkStoreError::InvalidStoredState(
                "quantum attempt ordinal is not contiguous".into(),
            ));
        }
        attempts.push(attempt);
    }
    let event_rows = sqlx::query(
        "SELECT run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at \
             FROM quantum_run_events WHERE run_id = ? ORDER BY sequence",
    )
    .bind(run.id.to_string())
    .fetch_all(&mut **transaction)
    .await?;
    let mut events = Vec::with_capacity(event_rows.len());
    let mut previous_timestamp = stored_timestamp(&run.created_at, "quantum run timestamp")?;
    for (index, event_row) in event_rows.iter().enumerate() {
        let event = event_from_row(event_row)?;
        if event.run_id != run.id || event.sequence != u64::try_from(index + 1).unwrap() {
            return Err(WorkStoreError::InvalidStoredState(
                "quantum event sequence is not contiguous".into(),
            ));
        }
        validate_event_slot(&event).map_err(|error| match error {
            QuantumRunError::Store(error) => error,
            _ => WorkStoreError::InvalidStoredState("invalid quantum event slot".into()),
        })?;
        let timestamp = stored_timestamp(&event.created_at, "quantum event timestamp")?;
        if timestamp < previous_timestamp {
            return Err(WorkStoreError::InvalidStoredState(
                "quantum event timestamps are out of order".into(),
            ));
        }
        previous_timestamp = timestamp;
        events.push(event);
    }
    if run.next_event_sequence != u64::try_from(events.len() + 1).unwrap() {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum event tail differs from run state".into(),
        ));
    }
    let run_updated = stored_timestamp(&run.updated_at, "quantum run update timestamp")?;
    if run_updated < stored_timestamp(&run.created_at, "quantum run creation timestamp")?
        || events
            .last()
            .is_some_and(|event| event.created_at != run.updated_at)
        || (events.is_empty() && run.updated_at != run.created_at)
    {
        return Err(invalid_lifecycle(
            "quantum run timestamp does not match its event tail",
        ));
    }
    let mut event_index = 0;
    let mut attempt_successors: Vec<AttemptSuccessor> = Vec::with_capacity(attempts.len());
    for (attempt_index, attempt) in attempts.iter().enumerate() {
        let first = event_index;
        while events
            .get(event_index)
            .is_some_and(|event| event.attempt_id == attempt.id)
        {
            event_index += 1;
        }
        if first == event_index {
            return Err(invalid_lifecycle(
                "quantum attempt is missing its contiguous event range",
            ));
        }
        let lifecycle = validate_attempt_lifecycle(
            run,
            attempt,
            &events[first..event_index],
            attempt_index + 1 == attempts.len(),
        )?;
        if attempt_index == 0 {
            if attempt.operation != QuantumAttemptOperation::Start {
                return Err(invalid_lifecycle("first quantum attempt is not Start"));
            }
        } else {
            let predecessor = &attempt_successors[attempt_index - 1];
            let valid = match (predecessor, attempt.operation) {
                (AttemptSuccessor::Retry, QuantumAttemptOperation::Retry) => true,
                (AttemptSuccessor::Resume(selected), QuantumAttemptOperation::Resume) => {
                    attempt.resume_checkpoint.as_ref() == Some(selected)
                }
                _ => false,
            };
            if !valid {
                return Err(invalid_lifecycle(
                    "quantum attempt operation is invalid for its predecessor",
                ));
            }
        }
        attempt_successors.push(lifecycle);
    }
    if event_index != events.len() {
        return Err(invalid_lifecycle(
            "quantum attempt event ranges are interleaved or out of ordinal order",
        ));
    }
    let latest_state = attempts.last().map(|attempt| attempt.state);
    let run_consistent = match run.state {
        QuantumRunState::Ready => latest_state.is_none(),
        QuantumRunState::Claimed => latest_state == Some(QuantumAttemptState::Claimed),
        QuantumRunState::Running => latest_state == Some(QuantumAttemptState::Dispatched),
        QuantumRunState::Retryable => {
            latest_state == Some(QuantumAttemptState::FailedBeforeDispatch)
        }
        QuantumRunState::Paused => latest_state == Some(QuantumAttemptState::Paused),
        QuantumRunState::CancelRequested => {
            latest_state == Some(QuantumAttemptState::CancelRequested)
        }
        QuantumRunState::Completed => latest_state == Some(QuantumAttemptState::Completed),
        QuantumRunState::Failed => latest_state == Some(QuantumAttemptState::FailedAfterDispatch),
        QuantumRunState::Cancelled => latest_state == Some(QuantumAttemptState::Cancelled),
        QuantumRunState::OutcomeUnknown => matches!(
            latest_state,
            Some(
                QuantumAttemptState::OutcomeUnknown
                    | QuantumAttemptState::FailedBeforeDispatch
                    | QuantumAttemptState::Paused
            )
        ),
    };
    if !run_consistent {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum run state contradicts its latest attempt".into(),
        ));
    }
    if run.state == QuantumRunState::Paused {
        let selected = match attempt_successors.last() {
            Some(AttemptSuccessor::Resume(selected)) => selected,
            _ => {
                return Err(invalid_lifecycle(
                    "paused quantum run has no selected checkpoint",
                ));
            }
        };
        if run.resume_checkpoint.as_ref() != Some(selected) {
            return Err(invalid_lifecycle(
                "paused quantum run pointer differs from its pause event",
            ));
        }
    }
    let checkpoint_rows = sqlx::query(
        "SELECT run_id, checkpoint_namespace, checkpoint_id, attempt_id, \
             parent_checkpoint_namespace, parent_checkpoint_id, saver_kind, checkpoint_map_json, \
             checkpoint_config_sha256, metadata_sha256, observed_event_sequence, attached_at \
             FROM quantum_run_checkpoints WHERE run_id = ? \
             ORDER BY checkpoint_namespace, checkpoint_id",
    )
    .bind(run.id.to_string())
    .fetch_all(&mut **transaction)
    .await?;
    let mut checkpoints = Vec::with_capacity(checkpoint_rows.len());
    for checkpoint_row in checkpoint_rows {
        let receipt = checkpoint_from_row(&checkpoint_row)?;
        validate_stored_checkpoint(run, &receipt).map_err(|error| match error {
            QuantumRunError::Store(error) => error,
            _ => WorkStoreError::InvalidStoredState("invalid quantum checkpoint".into()),
        })?;
        let observed = events
            .iter()
            .find(|event| event.sequence == receipt.observed_event_sequence)
            .ok_or_else(|| {
                WorkStoreError::InvalidStoredState("checkpoint observed event is missing".into())
            })?;
        if observed.attempt_id != receipt.attempt_id
            || stored_timestamp(&receipt.attached_at, "checkpoint attachment timestamp")?
                < stored_timestamp(&observed.created_at, "checkpoint event timestamp")?
        {
            return Err(WorkStoreError::InvalidStoredState(
                "checkpoint does not match its observed event".into(),
            ));
        }
        checkpoints.push(receipt);
    }
    for attempt in attempts
        .iter()
        .filter(|attempt| attempt.state == QuantumAttemptState::Paused)
    {
        let paused = events
            .iter()
            .find(|event| {
                event.attempt_id == attempt.id && event.kind == QuantumEventKind::AttemptPaused
            })
            .ok_or_else(|| invalid_lifecycle("paused attempt is missing its pause event"))?;
        let namespace = paused.payload["checkpoint_namespace"]
            .as_str()
            .ok_or_else(|| invalid_lifecycle("quantum pause payload is invalid"))?;
        let checkpoint_id = paused.payload["checkpoint_id"]
            .as_str()
            .ok_or_else(|| invalid_lifecycle("quantum pause payload is invalid"))?;
        let receipt = checkpoints
            .iter()
            .find(|receipt| {
                receipt.attempt_id == attempt.id
                    && receipt.checkpoint_namespace == namespace
                    && receipt.checkpoint_id == checkpoint_id
            })
            .ok_or_else(|| invalid_lifecycle("quantum pause event does not name its checkpoint"))?;
        if stored_timestamp(&receipt.attached_at, "checkpoint attachment timestamp")?
            > stored_timestamp(&paused.created_at, "quantum pause timestamp")?
        {
            return Err(invalid_lifecycle(
                "quantum checkpoint was attached after its pause event",
            ));
        }
    }
    Ok(())
}

impl WorkStore {
    pub async fn quantum_run_for_work(&self, work_id: &WorkId) -> RunResult<Option<QuantumRun>> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, work_id, intent_id, binding_digest, runtime_generation, \
             checkpoint_thread_id, graph_id, graph_revision_sha256, state, active_attempt_id, \
             latest_attempt_ordinal, next_event_sequence, resume_checkpoint_namespace, \
             resume_checkpoint_id, revision, created_at, updated_at \
             FROM quantum_runs WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        let run = row.as_ref().map(run_from_row).transpose()?;
        if let Some(run) = &run {
            verify_quantum_run_ledger(&mut transaction, run).await?;
        }
        transaction.commit().await?;
        Ok(run)
    }

    pub(crate) async fn quantum_request_expected_revision(
        &self,
        run_id: &QuantumRunId,
        request_id: &RunRequestId,
    ) -> RunResult<Option<u64>> {
        let mut transaction = self.pool.begin().await?;
        let run = load_run(&mut transaction, run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let sequence: Option<i64> = sqlx::query_scalar(
            "SELECT e.sequence FROM quantum_run_attempts a \
             JOIN quantum_run_events e ON e.run_id = a.run_id AND e.attempt_id = a.id \
             WHERE a.run_id = ? AND a.request_id = ? AND e.kind = 'attempt_claimed'",
        )
        .bind(run_id.to_string())
        .bind(request_id.to_string())
        .fetch_optional(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(sequence
            .map(|sequence| {
                u64::try_from(sequence)
                    .ok()
                    .and_then(|sequence| sequence.checked_sub(1))
                    .ok_or_else(|| invalid_lifecycle("quantum claim event sequence is invalid"))
            })
            .transpose()?)
    }

    pub async fn quantum_run(&self, run_id: &QuantumRunId) -> RunResult<Option<QuantumRun>> {
        let row = sqlx::query(
            "SELECT id, work_id, intent_id, binding_digest, runtime_generation, \
             checkpoint_thread_id, graph_id, graph_revision_sha256, state, active_attempt_id, \
             latest_attempt_ordinal, next_event_sequence, resume_checkpoint_namespace, \
             resume_checkpoint_id, revision, created_at, updated_at \
             FROM quantum_runs WHERE id = ?",
        )
        .bind(run_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref()
            .map(run_from_row)
            .transpose()
            .map_err(Into::into)
    }

    pub(crate) async fn quantum_request_replay_snapshot(
        &self,
        run_id: &QuantumRunId,
        request_id: &RunRequestId,
        input_sha256: &Sha256Digest,
        operation: QuantumAttemptOperation,
        resume_value_sha256: Option<&Sha256Digest>,
    ) -> RunResult<Option<DurableQuantumRequestReplay>> {
        let mut transaction = self.pool.begin().await?;
        let run = load_run(&mut transaction, run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let row = sqlx::query(
            "SELECT id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             resume_checkpoint_namespace, resume_checkpoint_id, resume_value_sha256, state, \
             claimed_at, dispatched_at, finished_at FROM quantum_run_attempts \
             WHERE run_id = ? AND request_id = ?",
        )
        .bind(run_id.to_string())
        .bind(request_id.to_string())
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else {
            transaction.commit().await?;
            return Ok(None);
        };
        let attempt = attempt_from_row(&row)?;
        validate_replay_request(&attempt, input_sha256, operation, resume_value_sha256)?;
        let row = sqlx::query(
            "SELECT run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at \
             FROM quantum_run_events WHERE run_id = ? AND attempt_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(attempt.run_id.to_string())
        .bind(attempt.id.to_string())
        .fetch_one(&mut *transaction)
        .await?;
        let terminal_event = event_from_row(&row)?;
        let checkpoint = if attempt.state == QuantumAttemptState::Paused {
            let namespace = terminal_event.payload["checkpoint_namespace"]
                .as_str()
                .ok_or(QuantumRunError::CheckpointConflict)?;
            let checkpoint_id = terminal_event.payload["checkpoint_id"]
                .as_str()
                .ok_or(QuantumRunError::CheckpointConflict)?;
            let checkpoint =
                load_checkpoint(&mut transaction, &attempt.run_id, namespace, checkpoint_id)
                    .await?;
            if checkpoint.attempt_id != attempt.id {
                return Err(QuantumRunError::CheckpointConflict);
            }
            Some(checkpoint)
        } else {
            None
        };
        transaction.commit().await?;
        Ok(Some(DurableQuantumRequestReplay {
            run,
            attempt,
            terminal_event,
            checkpoint,
        }))
    }

    pub(crate) async fn quantum_resume_checkpoint(
        &self,
        run: &QuantumRun,
    ) -> RunResult<QuantumCheckpointReceipt> {
        let (namespace, checkpoint_id) = run
            .resume_checkpoint
            .as_ref()
            .ok_or(QuantumRunError::CheckpointConflict)?;
        let mut transaction = self.pool.begin().await?;
        let stored_run = load_run(&mut transaction, &run.id).await?;
        if stored_run != *run {
            return Err(QuantumRunError::StaleRevision);
        }
        let receipt = load_checkpoint(&mut transaction, &run.id, namespace, checkpoint_id).await?;
        transaction.commit().await?;
        Ok(receipt)
    }

    pub async fn ensure_quantum_run(
        &self,
        authorization: &BoundSandboxAuthorization,
        graph: &RunGraphPin,
    ) -> RunResult<QuantumRun> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query(
            "SELECT id, work_id, intent_id, binding_digest, runtime_generation, \
             checkpoint_thread_id, graph_id, graph_revision_sha256, state, active_attempt_id, \
             latest_attempt_ordinal, next_event_sequence, resume_checkpoint_namespace, \
             resume_checkpoint_id, revision, created_at, updated_at \
             FROM quantum_runs WHERE work_id = ?",
        )
        .bind(authorization.intent.work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(row) = existing {
            let run = run_from_row(&row)?;
            if run.intent_id != authorization.intent.id
                || run.binding_digest != authorization.binding.binding_digest
                || run.runtime_generation != authorization.binding.runtime_generation
            {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "quantum run differs from admitted binding".into(),
                )));
            }
            if run.graph != StoredGraphPin::from(graph) {
                return Err(QuantumRunError::GraphConflict);
            }
            transaction.commit().await?;
            return Ok(run);
        }
        let binding_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sandbox_bindings WHERE work_id = ? AND intent_id = ? \
             AND binding_digest = ? AND runtime_generation = ?",
        )
        .bind(authorization.intent.work_id.as_str())
        .bind(&authorization.intent.id)
        .bind(&authorization.binding.binding_digest)
        .bind(&authorization.binding.runtime_generation)
        .fetch_one(&mut *transaction)
        .await?;
        if binding_exists != 1 || authorization.intent.work_id != authorization.binding.work_id {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "authorization does not match stored sandbox binding".into(),
            )));
        }
        let run_id = QuantumRunId::new();
        let checkpoint_thread_id = Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO quantum_runs \
             (id, work_id, intent_id, binding_digest, runtime_generation, checkpoint_thread_id, \
              graph_id, graph_revision_sha256, state, active_attempt_id, latest_attempt_ordinal, \
              next_event_sequence, resume_checkpoint_namespace, resume_checkpoint_id, revision, \
              created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'ready', NULL, 0, 1, NULL, NULL, 0, ?, ?)",
        )
        .bind(run_id.to_string())
        .bind(authorization.intent.work_id.as_str())
        .bind(&authorization.intent.id)
        .bind(&authorization.binding.binding_digest)
        .bind(&authorization.binding.runtime_generation)
        .bind(&checkpoint_thread_id)
        .bind(graph.graph_id())
        .bind(graph.revision_sha256().as_str())
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        let run = load_run(&mut transaction, &run_id).await?;
        transaction.commit().await?;
        Ok(run)
    }

    pub async fn claim_quantum_attempt(
        &self,
        run_id: &QuantumRunId,
        expected_revision: u64,
        request_id: &RunRequestId,
        operation: ClaimOperation<'_>,
        process_id: &ProcessInstanceId,
        input_sha256: &Sha256Digest,
    ) -> RunResult<ClaimDecision> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut run = load_run(&mut transaction, run_id).await?;
        let digest = request_digest(&operation, input_sha256);
        let existing = sqlx::query(
            "SELECT id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             resume_checkpoint_namespace, resume_checkpoint_id, resume_value_sha256, state, \
             claimed_at, dispatched_at, finished_at \
             FROM quantum_run_attempts WHERE run_id = ? AND request_id = ?",
        )
        .bind(run_id.to_string())
        .bind(request_id.to_string())
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(row) = existing {
            let attempt = attempt_from_row(&row)?;
            if attempt.request_sha256 != digest {
                return Err(QuantumRunError::RequestConflict);
            }
            transaction.commit().await?;
            return Ok(ClaimDecision::Replay(attempt));
        }
        if run.revision != expected_revision {
            return Err(QuantumRunError::StaleRevision);
        }
        if run.active_attempt_id.is_some() {
            return Err(QuantumRunError::ActiveAttempt);
        }
        let valid_operation = matches!(
            (&operation, run.state),
            (ClaimOperation::Start, QuantumRunState::Ready)
                | (ClaimOperation::Retry, QuantumRunState::Retryable)
                | (
                    ClaimOperation::VerifiedResume { .. },
                    QuantumRunState::Paused
                )
        );
        if !valid_operation {
            return Err(QuantumRunError::InvalidOperation);
        }
        if let ClaimOperation::VerifiedResume {
            checkpoint,
            verification,
            ..
        } = &operation
        {
            if verification.receipt() != *checkpoint {
                return Err(QuantumRunError::CheckpointConflict);
            }
            if checkpoint.run_id != run.id
                || run.resume_checkpoint.as_ref()
                    != Some(&(
                        checkpoint.checkpoint_namespace.clone(),
                        checkpoint.checkpoint_id.clone(),
                    ))
            {
                return Err(QuantumRunError::CheckpointConflict);
            }
            let stored = load_checkpoint(
                &mut transaction,
                &run.id,
                &checkpoint.checkpoint_namespace,
                &checkpoint.checkpoint_id,
            )
            .await?;
            if &stored != *checkpoint {
                return Err(QuantumRunError::CheckpointConflict);
            }
        }
        if run.next_event_sequence > u64::try_from(LAST_ORDINARY_EVENT_SEQUENCE - 1).unwrap() {
            let now = chrono::Utc::now().to_rfc3339();
            let latest_attempt_id: String = sqlx::query_scalar(
                "SELECT id FROM quantum_run_attempts WHERE run_id = ? AND ordinal = ?",
            )
            .bind(run.id.to_string())
            .bind(
                i64::try_from(run.latest_attempt_ordinal)
                    .map_err(|_| QuantumRunError::StaleRevision)?,
            )
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or_else(|| {
                QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "event capacity exhausted without an attempt".into(),
                ))
            })?;
            let latest_attempt_id: QuantumAttemptId = latest_attempt_id.parse()?;
            append_event(
                &mut transaction,
                &run,
                &latest_attempt_id,
                QuantumEventKind::OutcomeUnknown,
                json!({"reason": "insufficient_event_capacity"}),
                &now,
            )
            .await?;
            let changed = sqlx::query(
                "UPDATE quantum_runs SET state = 'outcome_unknown', revision = revision + 1, \
                 next_event_sequence = next_event_sequence + 1, \
                 resume_checkpoint_namespace = NULL, resume_checkpoint_id = NULL, updated_at = ? \
                 WHERE id = ? AND revision = ? AND active_attempt_id IS NULL",
            )
            .bind(&now)
            .bind(run.id.to_string())
            .bind(i64::try_from(run.revision).map_err(|_| QuantumRunError::StaleRevision)?)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(QuantumRunError::StaleRevision);
            }
            transaction.commit().await?;
            return Ok(ClaimDecision::Closed(
                self.quantum_run(run_id)
                    .await?
                    .ok_or(QuantumRunError::MissingRun)?,
            ));
        }
        let attempt_id = QuantumAttemptId::new();
        let token = claim_token();
        let token_sha256 = hex_sha256(&token);
        let ordinal = run.latest_attempt_ordinal + 1;
        let now = chrono::Utc::now().to_rfc3339();
        let (operation_name, checkpoint_namespace, checkpoint_id, resume_value_sha256) =
            operation_parts(&operation);
        sqlx::query(
            "INSERT INTO quantum_run_attempts \
             (id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
              claim_token_sha256, resume_checkpoint_namespace, resume_checkpoint_id, \
              resume_value_sha256, state, claimed_at, dispatched_at, finished_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'claimed', ?, NULL, NULL)",
        )
        .bind(attempt_id.to_string())
        .bind(run.id.to_string())
        .bind(i64::try_from(ordinal).map_err(|_| QuantumRunError::StaleRevision)?)
        .bind(operation_name)
        .bind(request_id.to_string())
        .bind(digest.as_str())
        .bind(process_id.to_string())
        .bind(token_sha256)
        .bind(checkpoint_namespace)
        .bind(checkpoint_id)
        .bind(resume_value_sha256.map(Sha256Digest::as_str))
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        append_event(
            &mut transaction,
            &run,
            &attempt_id,
            QuantumEventKind::AttemptClaimed,
            json!({"operation": operation_name, "ordinal": ordinal}),
            &now,
        )
        .await?;
        let changed = sqlx::query(
            "UPDATE quantum_runs SET state = 'claimed', active_attempt_id = ?, \
             latest_attempt_ordinal = ?, next_event_sequence = next_event_sequence + 1, \
             resume_checkpoint_namespace = NULL, resume_checkpoint_id = NULL, \
             revision = revision + 1, updated_at = ? \
             WHERE id = ? AND revision = ? AND active_attempt_id IS NULL",
        )
        .bind(attempt_id.to_string())
        .bind(i64::try_from(ordinal).map_err(|_| QuantumRunError::StaleRevision)?)
        .bind(&now)
        .bind(run.id.to_string())
        .bind(i64::try_from(run.revision).map_err(|_| QuantumRunError::StaleRevision)?)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(QuantumRunError::StaleRevision);
        }
        run.revision += 1;
        transaction.commit().await?;
        Ok(ClaimDecision::Claimed(AttemptClaim {
            run_id: run.id,
            attempt_id,
            token,
            revision: run.revision,
        }))
    }

    pub async fn commit_quantum_dispatch(
        &self,
        pending: &mut PendingQuantumDispatch,
    ) -> RunResult<DispatchedAttempt> {
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::DispatchPreCommit) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "injected pre-commit dispatch failure",
            )));
        }
        pending.begin()?;
        let claim = pending.claim()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &claim.run_id).await?;
        if run.revision != claim.revision
            || run.state != QuantumRunState::Claimed
            || run.active_attempt_id.as_ref() != Some(&claim.attempt_id)
        {
            return Err(QuantumRunError::StaleCapability);
        }
        if run.next_event_sequence > u64::try_from(LAST_ORDINARY_EVENT_SEQUENCE).unwrap() {
            return Err(QuantumRunError::EventBudgetExhausted);
        }
        let now = chrono::Utc::now().to_rfc3339();
        let token_sha256 = hex_sha256(&claim.token);
        let changed = sqlx::query(
            "UPDATE quantum_run_attempts SET state = 'dispatched', dispatched_at = ? \
             WHERE id = ? AND run_id = ? AND state = 'claimed' AND claim_token_sha256 = ?",
        )
        .bind(&now)
        .bind(claim.attempt_id.to_string())
        .bind(claim.run_id.to_string())
        .bind(token_sha256)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(QuantumRunError::StaleCapability);
        }
        append_event(
            &mut transaction,
            &run,
            &claim.attempt_id,
            QuantumEventKind::AttemptDispatched,
            json!({}),
            &now,
        )
        .await?;
        update_active_run(
            &mut transaction,
            &run,
            &claim.attempt_id,
            QuantumRunState::Running,
            false,
            None,
            &now,
        )
        .await?;
        transaction.commit().await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Dispatch) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "injected dispatch acknowledgement loss".into(),
            )));
        }
        let claim = pending.take_claim()?;
        Ok(DispatchedAttempt {
            run_id: claim.run_id,
            attempt_id: claim.attempt_id,
            token: claim.token,
            revision: claim.revision + 1,
            last_event_sequence: run.next_event_sequence,
            next_observation_ordinal: NonZeroU32::MIN,
            saver_activation: Some(SaverActivationPermit),
        })
    }

    pub async fn resolve_quantum_dispatch(
        &self,
        pending: &mut PendingQuantumDispatch,
    ) -> RunResult<QuantumDispatchResolution> {
        let claim = pending.claim()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &claim.run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let attempt = sqlx::query(
            "SELECT id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             resume_checkpoint_namespace, resume_checkpoint_id, resume_value_sha256, state, \
             claimed_at, dispatched_at, finished_at FROM quantum_run_attempts \
             WHERE id = ? AND run_id = ? AND claim_token_sha256 = ?",
        )
        .bind(claim.attempt_id.to_string())
        .bind(claim.run_id.to_string())
        .bind(hex_sha256(&claim.token))
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(QuantumRunError::StaleCapability)
        .and_then(|row| attempt_from_row(&row).map_err(Into::into))?;
        let dispatch_events: Vec<String> = sqlx::query_scalar(
            "SELECT created_at FROM quantum_run_events \
             WHERE run_id = ? AND attempt_id = ? AND kind = 'attempt_dispatched' \
             ORDER BY sequence",
        )
        .bind(claim.run_id.to_string())
        .bind(claim.attempt_id.to_string())
        .fetch_all(&mut *transaction)
        .await?;

        enum ResolutionKind {
            Claimed,
            Dispatched,
            Closed,
        }

        let kind = if run.revision == claim.revision
            && run.state == QuantumRunState::Claimed
            && run.active_attempt_id.as_ref() == Some(&claim.attempt_id)
            && attempt.state == QuantumAttemptState::Claimed
            && attempt.dispatched_at.is_none()
            && dispatch_events.is_empty()
        {
            ResolutionKind::Claimed
        } else if run.revision == claim.revision + 1
            && run.state == QuantumRunState::Running
            && run.active_attempt_id.as_ref() == Some(&claim.attempt_id)
            && attempt.state == QuantumAttemptState::Dispatched
            && attempt.dispatched_at.as_ref() == dispatch_events.first()
            && dispatch_events.len() == 1
        {
            ResolutionKind::Dispatched
        } else if run.active_attempt_id.as_ref() != Some(&claim.attempt_id)
            && match attempt.state {
                QuantumAttemptState::FailedBeforeDispatch => {
                    dispatch_events.is_empty()
                        && matches!(
                            run.state,
                            QuantumRunState::Retryable
                                | QuantumRunState::Paused
                                | QuantumRunState::OutcomeUnknown
                        )
                }
                QuantumAttemptState::OutcomeUnknown => {
                    dispatch_events.len() == 1
                        && attempt.dispatched_at.as_ref() == dispatch_events.first()
                        && run.state == QuantumRunState::OutcomeUnknown
                }
                _ => false,
            }
        {
            ResolutionKind::Closed
        } else {
            return Err(QuantumRunError::StaleCapability);
        };
        transaction.commit().await?;
        let claim = pending.take_claim()?;
        Ok(match kind {
            ResolutionKind::Claimed => QuantumDispatchResolution::Claimed(claim),
            ResolutionKind::Dispatched => {
                QuantumDispatchResolution::Dispatched(DispatchedAttempt {
                    run_id: claim.run_id,
                    attempt_id: claim.attempt_id,
                    token: claim.token,
                    revision: claim.revision + 1,
                    last_event_sequence: run.next_event_sequence - 1,
                    next_observation_ordinal: NonZeroU32::MIN,
                    saver_activation: Some(SaverActivationPermit),
                })
            }
            ResolutionKind::Closed => QuantumDispatchResolution::Closed(Box::new(run)),
        })
    }

    pub async fn fail_quantum_before_dispatch(
        &self,
        claim: &AttemptClaim,
        reason: &str,
    ) -> RunResult<QuantumRun> {
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::RejectionPreCommit) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "injected pre-commit rejection failure",
            )));
        }
        validate_reason(reason)?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &claim.run_id).await?;
        if run.revision != claim.revision
            || run.state != QuantumRunState::Claimed
            || run.active_attempt_id.as_ref() != Some(&claim.attempt_id)
        {
            return Err(QuantumRunError::StaleCapability);
        }
        let attempt_operation: (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT operation, resume_checkpoint_namespace, resume_checkpoint_id \
             FROM quantum_run_attempts WHERE id = ? AND run_id = ?",
        )
        .bind(claim.attempt_id.to_string())
        .bind(claim.run_id.to_string())
        .fetch_one(&mut *transaction)
        .await?;
        let restore_resume = match attempt_operation {
            (operation, Some(namespace), Some(checkpoint_id)) if operation == "resume" => {
                Some((namespace, checkpoint_id))
            }
            (operation, None, None) if operation != "resume" => None,
            _ => {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "claimed attempt has invalid resume ownership".into(),
                )));
            }
        };
        let now = chrono::Utc::now().to_rfc3339();
        let changed = sqlx::query(
            "UPDATE quantum_run_attempts SET state = 'failed_before_dispatch', finished_at = ? \
             WHERE id = ? AND run_id = ? AND state = 'claimed' AND claim_token_sha256 = ?",
        )
        .bind(&now)
        .bind(claim.attempt_id.to_string())
        .bind(claim.run_id.to_string())
        .bind(hex_sha256(&claim.token))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(QuantumRunError::StaleCapability);
        }
        append_event(
            &mut transaction,
            &run,
            &claim.attempt_id,
            QuantumEventKind::FailedBeforeDispatch,
            json!({"reason": reason}),
            &now,
        )
        .await?;
        update_active_run(
            &mut transaction,
            &run,
            &claim.attempt_id,
            if restore_resume.is_some() {
                QuantumRunState::Paused
            } else {
                QuantumRunState::Retryable
            },
            true,
            restore_resume
                .as_ref()
                .map(|checkpoint| (checkpoint.0.as_str(), checkpoint.1.as_str())),
            &now,
        )
        .await?;
        let updated = load_run(&mut transaction, &run.id).await?;
        transaction.commit().await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Rejection) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "injected rejection acknowledgement loss".into(),
            )));
        }
        Ok(updated)
    }

    pub(super) async fn commit_quantum_dispatch_rejection(
        &self,
        pending: &mut PendingQuantumDispatch,
        reason: &str,
    ) -> RunResult<QuantumRun> {
        pending.begin()?;
        let run = self
            .fail_quantum_before_dispatch(pending.claim()?, reason)
            .await?;
        pending.take_claim()?;
        Ok(run)
    }

    pub(super) async fn resolve_quantum_dispatch_rejection(
        &self,
        pending: &mut PendingQuantumDispatch,
        reason: &str,
    ) -> RunResult<QuantumDispatchResolution> {
        validate_reason(reason)?;
        let claim = pending.claim()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &claim.run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let is_claimed = run.revision == claim.revision
            && run.state == QuantumRunState::Claimed
            && run.active_attempt_id.as_ref() == Some(&claim.attempt_id);
        let is_rejected = run.revision == claim.revision + 1
            && run.active_attempt_id.is_none()
            && matches!(
                run.state,
                QuantumRunState::Retryable | QuantumRunState::Paused
            );
        if !is_claimed && !is_rejected {
            return Err(QuantumRunError::StaleCapability);
        }
        if is_rejected {
            let expected = canonical_json(&json!({"reason": reason}), MAX_OBSERVATION_BYTES)?.0;
            let row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT attempt_id, kind, payload_json FROM quantum_run_events \
                 WHERE run_id = ? AND sequence = ?",
            )
            .bind(claim.run_id.to_string())
            .bind(
                i64::try_from(run.next_event_sequence.saturating_sub(1))
                    .map_err(|_| QuantumRunError::StaleCapability)?,
            )
            .fetch_optional(&mut *transaction)
            .await?;
            if row
                != Some((
                    claim.attempt_id.to_string(),
                    QuantumEventKind::FailedBeforeDispatch.as_str().to_string(),
                    expected,
                ))
            {
                return Err(QuantumRunError::RequestConflict);
            }
        }
        transaction.commit().await?;
        self.resolve_quantum_dispatch(pending).await
    }

    pub(crate) async fn commit_quantum_cancel(
        &self,
        pending: &mut PendingQuantumCancel,
    ) -> RunResult<()> {
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::CancelPreCommit) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "injected pre-commit cancel failure",
            )));
        }
        pending.begin()?;
        let (dispatch, reason) = pending.pending()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &dispatch.run_id).await?;
        validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
        if run.next_event_sequence > u64::try_from(FIRST_RESERVED_EVENT_SEQUENCE).unwrap() {
            return Err(QuantumRunError::EventBudgetExhausted);
        }
        let now = chrono::Utc::now().to_rfc3339();
        let changed = sqlx::query(
            "UPDATE quantum_run_attempts SET state = 'cancel_requested' \
             WHERE id = ? AND run_id = ? AND state = 'dispatched' AND claim_token_sha256 = ?",
        )
        .bind(dispatch.attempt_id.to_string())
        .bind(dispatch.run_id.to_string())
        .bind(hex_sha256(&dispatch.token))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(QuantumRunError::StaleCapability);
        }
        append_event(
            &mut transaction,
            &run,
            &dispatch.attempt_id,
            QuantumEventKind::CancelRequested,
            json!({"reason": reason.as_str()}),
            &now,
        )
        .await?;
        update_active_run(
            &mut transaction,
            &run,
            &dispatch.attempt_id,
            QuantumRunState::CancelRequested,
            false,
            None,
            &now,
        )
        .await?;
        transaction.commit().await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Cancel) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "injected cancel acknowledgement loss".into(),
            )));
        }
        let (dispatch, _) = pending.take_pending()?;
        pending.state = PendingCancelState::Resolved(CancelCommitResolution::Requested(
            CancelRequestedAttempt {
                run_id: dispatch.run_id,
                attempt_id: dispatch.attempt_id,
                token: dispatch.token,
                revision: dispatch.revision + 1,
                last_event_sequence: dispatch.last_event_sequence + 1,
            },
        ));
        Ok(())
    }

    pub(crate) async fn resolve_quantum_cancel(
        &self,
        pending: &mut PendingQuantumCancel,
    ) -> RunResult<()> {
        let (dispatch, reason) = pending.pending()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &dispatch.run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let resolution = if run.revision == dispatch.revision
            && run.state == QuantumRunState::Running
            && run.active_attempt_id.as_ref() == Some(&dispatch.attempt_id)
        {
            validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
            None
        } else if run.revision == dispatch.revision + 1
            && run.state == QuantumRunState::CancelRequested
            && run.active_attempt_id.as_ref() == Some(&dispatch.attempt_id)
            && run.next_event_sequence == dispatch.last_event_sequence + 2
        {
            let row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT attempt_id, kind, payload_json FROM quantum_run_events \
                 WHERE run_id = ? AND sequence = ?",
            )
            .bind(dispatch.run_id.to_string())
            .bind(
                i64::try_from(dispatch.last_event_sequence + 1)
                    .map_err(|_| QuantumRunError::StaleCapability)?,
            )
            .fetch_optional(&mut *transaction)
            .await?;
            let expected =
                canonical_json(&json!({"reason": reason.as_str()}), MAX_OBSERVATION_BYTES)?.0;
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM quantum_run_attempts WHERE id = ? AND run_id = ? \
                 AND state = 'cancel_requested' AND claim_token_sha256 = ?",
            )
            .bind(dispatch.attempt_id.to_string())
            .bind(dispatch.run_id.to_string())
            .bind(hex_sha256(&dispatch.token))
            .fetch_one(&mut *transaction)
            .await?;
            if row
                != Some((
                    dispatch.attempt_id.to_string(),
                    QuantumEventKind::CancelRequested.as_str().to_string(),
                    expected,
                ))
                || count != 1
            {
                return Err(QuantumRunError::RequestConflict);
            }
            Some(())
        } else {
            return Err(QuantumRunError::StaleCapability);
        };
        transaction.commit().await?;
        let (dispatch, _) = pending.take_pending()?;
        pending.state = PendingCancelState::Resolved(match resolution {
            None => CancelCommitResolution::Absent(dispatch),
            Some(()) => CancelCommitResolution::Requested(CancelRequestedAttempt {
                run_id: dispatch.run_id,
                attempt_id: dispatch.attempt_id,
                token: dispatch.token,
                revision: dispatch.revision + 1,
                last_event_sequence: dispatch.last_event_sequence + 1,
            }),
        });
        Ok(())
    }

    pub(crate) async fn commit_quantum_terminal(
        &self,
        pending: &mut PendingQuantumTerminal,
    ) -> RunResult<()> {
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::TerminalPreCommit) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "injected pre-commit terminal failure",
            )));
        }
        pending.begin()?;
        let (authority, intent) = pending.pending()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run_id = match authority {
            TerminalAuthority::Running(dispatch) => &dispatch.run_id,
            TerminalAuthority::Cancelling(cancel) => &cancel.run_id,
        };
        let run = load_run(&mut transaction, run_id).await?;
        let now = chrono::Utc::now().to_rfc3339();
        match authority {
            TerminalAuthority::Running(dispatch) => {
                validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
                let (attempt_state, run_state, event_kind, payload, resume_checkpoint) =
                    match intent {
                        TerminalIntent::Completed => (
                            QuantumAttemptState::Completed,
                            QuantumRunState::Completed,
                            QuantumEventKind::AttemptCompleted,
                            json!({}),
                            None,
                        ),
                        TerminalIntent::Failed { code } => (
                            QuantumAttemptState::FailedAfterDispatch,
                            QuantumRunState::Failed,
                            QuantumEventKind::AttemptFailed,
                            json!({"code": code}),
                            None,
                        ),
                        TerminalIntent::Paused(checkpoint) => {
                            let stored = load_checkpoint(
                                &mut transaction,
                                &run.id,
                                &checkpoint.checkpoint_namespace,
                                &checkpoint.checkpoint_id,
                            )
                            .await?;
                            if stored != **checkpoint || stored.attempt_id != dispatch.attempt_id {
                                return Err(QuantumRunError::CheckpointConflict);
                            }
                            (
                                QuantumAttemptState::Paused,
                                QuantumRunState::Paused,
                                QuantumEventKind::AttemptPaused,
                                json!({
                                    "checkpoint_namespace": checkpoint.checkpoint_namespace,
                                    "checkpoint_id": checkpoint.checkpoint_id,
                                }),
                                Some((
                                    checkpoint.checkpoint_namespace.as_str(),
                                    checkpoint.checkpoint_id.as_str(),
                                )),
                            )
                        }
                        TerminalIntent::OutcomeUnknown { reason } => (
                            QuantumAttemptState::OutcomeUnknown,
                            QuantumRunState::OutcomeUnknown,
                            QuantumEventKind::OutcomeUnknown,
                            json!({"reason": reason}),
                            None,
                        ),
                        TerminalIntent::Cancelled => {
                            return Err(QuantumRunError::InvalidOperation);
                        }
                    };
                finish_dispatched_attempt(
                    &mut transaction,
                    &run,
                    dispatch,
                    FinishedDispatch {
                        attempt_state,
                        run_state,
                        event_kind,
                        payload,
                        resume_checkpoint,
                        now: &now,
                    },
                )
                .await?;
            }
            TerminalAuthority::Cancelling(cancel) => {
                validate_cancel_capability(&mut transaction, &run, cancel).await?;
                let (attempt_state, run_state, event_kind, payload) = match intent {
                    TerminalIntent::Cancelled => (
                        QuantumAttemptState::Cancelled,
                        QuantumRunState::Cancelled,
                        QuantumEventKind::AttemptCancelled,
                        json!({}),
                    ),
                    TerminalIntent::OutcomeUnknown { reason } => (
                        QuantumAttemptState::OutcomeUnknown,
                        QuantumRunState::OutcomeUnknown,
                        QuantumEventKind::OutcomeUnknown,
                        json!({"reason": reason}),
                    ),
                    _ => return Err(QuantumRunError::InvalidOperation),
                };
                finish_cancel_requested_attempt(
                    &mut transaction,
                    &run,
                    cancel,
                    FinishedDispatch {
                        attempt_state,
                        run_state,
                        event_kind,
                        payload,
                        resume_checkpoint: None,
                        now: &now,
                    },
                )
                .await?;
            }
        }
        let updated = load_run(&mut transaction, &run.id).await?;
        transaction.commit().await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Terminal) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "injected terminal acknowledgement loss".into(),
            )));
        }
        pending.take_pending()?;
        pending.state =
            PendingTerminalState::Resolved(TerminalCommitResolution::Closed(Box::new(updated)));
        Ok(())
    }

    pub(crate) async fn resolve_quantum_terminal(
        &self,
        pending: &mut PendingQuantumTerminal,
    ) -> RunResult<()> {
        let (authority, intent) = pending.pending()?;
        let (run_id, attempt_id, token, revision, last_event_sequence, active_state) =
            match authority {
                TerminalAuthority::Running(dispatch) => (
                    &dispatch.run_id,
                    &dispatch.attempt_id,
                    &dispatch.token,
                    dispatch.revision,
                    dispatch.last_event_sequence,
                    QuantumRunState::Running,
                ),
                TerminalAuthority::Cancelling(cancel) => (
                    &cancel.run_id,
                    &cancel.attempt_id,
                    &cancel.token,
                    cancel.revision,
                    cancel.last_event_sequence,
                    QuantumRunState::CancelRequested,
                ),
            };
        let (closed_run_state, closed_attempt_state, event_kind, payload) = match intent {
            TerminalIntent::Completed => (
                QuantumRunState::Completed,
                QuantumAttemptState::Completed,
                QuantumEventKind::AttemptCompleted,
                json!({}),
            ),
            TerminalIntent::Paused(checkpoint) => (
                QuantumRunState::Paused,
                QuantumAttemptState::Paused,
                QuantumEventKind::AttemptPaused,
                json!({
                    "checkpoint_namespace": checkpoint.checkpoint_namespace,
                    "checkpoint_id": checkpoint.checkpoint_id,
                }),
            ),
            TerminalIntent::Failed { code } => (
                QuantumRunState::Failed,
                QuantumAttemptState::FailedAfterDispatch,
                QuantumEventKind::AttemptFailed,
                json!({"code": code}),
            ),
            TerminalIntent::Cancelled => (
                QuantumRunState::Cancelled,
                QuantumAttemptState::Cancelled,
                QuantumEventKind::AttemptCancelled,
                json!({}),
            ),
            TerminalIntent::OutcomeUnknown { reason } => (
                QuantumRunState::OutcomeUnknown,
                QuantumAttemptState::OutcomeUnknown,
                QuantumEventKind::OutcomeUnknown,
                json!({"reason": reason}),
            ),
        };
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let closed = if run.revision == revision
            && run.state == active_state
            && run.active_attempt_id.as_ref() == Some(attempt_id)
        {
            match authority {
                TerminalAuthority::Running(dispatch) => {
                    validate_dispatch_capability(&mut transaction, &run, dispatch).await?
                }
                TerminalAuthority::Cancelling(cancel) => {
                    validate_cancel_capability(&mut transaction, &run, cancel).await?
                }
            }
            false
        } else if run.revision == revision + 1
            && run.state == closed_run_state
            && run.active_attempt_id.is_none()
            && run.next_event_sequence == last_event_sequence + 2
        {
            if let TerminalIntent::Paused(checkpoint) = intent {
                let stored = load_checkpoint(
                    &mut transaction,
                    &run.id,
                    &checkpoint.checkpoint_namespace,
                    &checkpoint.checkpoint_id,
                )
                .await?;
                if stored != **checkpoint
                    || stored.attempt_id != *attempt_id
                    || run.resume_checkpoint.as_ref()
                        != Some(&(
                            checkpoint.checkpoint_namespace.clone(),
                            checkpoint.checkpoint_id.clone(),
                        ))
                {
                    return Err(QuantumRunError::CheckpointConflict);
                }
            }
            let expected_payload = canonical_json(&payload, MAX_OBSERVATION_BYTES)?.0;
            let row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT attempt_id, kind, payload_json FROM quantum_run_events \
                 WHERE run_id = ? AND sequence = ?",
            )
            .bind(run_id.to_string())
            .bind(
                i64::try_from(last_event_sequence + 1)
                    .map_err(|_| QuantumRunError::StaleCapability)?,
            )
            .fetch_optional(&mut *transaction)
            .await?;
            let stored_state: Option<String> = sqlx::query_scalar(
                "SELECT state FROM quantum_run_attempts WHERE id = ? AND run_id = ? \
                 AND claim_token_sha256 = ?",
            )
            .bind(attempt_id.to_string())
            .bind(run_id.to_string())
            .bind(hex_sha256(token))
            .fetch_optional(&mut *transaction)
            .await?;
            if row
                != Some((
                    attempt_id.to_string(),
                    event_kind.as_str().to_string(),
                    expected_payload,
                ))
                || stored_state.as_deref() != Some(closed_attempt_state.as_str())
            {
                return Err(QuantumRunError::RequestConflict);
            }
            true
        } else {
            return Err(QuantumRunError::StaleCapability);
        };
        transaction.commit().await?;
        let (authority, _) = pending.take_pending()?;
        pending.state = PendingTerminalState::Resolved(if closed {
            TerminalCommitResolution::Closed(Box::new(run))
        } else {
            TerminalCommitResolution::Active(authority)
        });
        Ok(())
    }

    pub(crate) async fn commit_quantum_observation(
        &self,
        pending: &mut PendingQuantumObservation,
    ) -> RunResult<()> {
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::ObservationPreCommit) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "injected pre-commit observation failure",
            )));
        }
        pending.begin()?;
        let (dispatch, ordinal, payload, request_sha256) = pending.pending()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &dispatch.run_id).await?;
        validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
        if run.next_event_sequence != dispatch.last_event_sequence + 1 {
            return Err(QuantumRunError::StaleCapability);
        }
        let committed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM quantum_observation_commits \
             WHERE run_id = ? AND attempt_id = ?",
        )
        .bind(dispatch.run_id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .fetch_one(&mut *transaction)
        .await?;
        if u32::try_from(committed + 1).ok() != Some(ordinal.0.get()) {
            return Err(QuantumRunError::StaleCapability);
        }
        let now = chrono::Utc::now().to_rfc3339();
        if run.next_event_sequence <= u64::try_from(LAST_ORDINARY_EVENT_SEQUENCE).unwrap() {
            append_event(
                &mut transaction,
                &run,
                &dispatch.attempt_id,
                QuantumEventKind::Observation,
                payload.clone(),
                &now,
            )
            .await?;
            sqlx::query(
                "INSERT INTO quantum_observation_commits \
                 (run_id, attempt_id, ordinal, request_sha256, event_sequence, decision, committed_at) \
                 VALUES (?, ?, ?, ?, ?, 'recorded', ?)",
            )
            .bind(dispatch.run_id.to_string())
            .bind(dispatch.attempt_id.to_string())
            .bind(i64::from(ordinal.0.get()))
            .bind(request_sha256.as_str())
            .bind(i64::try_from(run.next_event_sequence).map_err(|_| QuantumRunError::EventBudgetExhausted)?)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
            update_active_run(
                &mut transaction,
                &run,
                &dispatch.attempt_id,
                QuantumRunState::Running,
                false,
                None,
                &now,
            )
            .await?;
            transaction.commit().await?;
            #[cfg(test)]
            if self.take_quantum_ack_loss(super::QuantumAckLoss::Observation) {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "injected observation acknowledgement loss".into(),
                )));
            }
            let (mut dispatch, ordinal, _, _) = pending.take_pending()?;
            dispatch.revision += 1;
            dispatch.last_event_sequence += 1;
            dispatch.next_observation_ordinal = NonZeroU32::new(ordinal.0.get() + 1).unwrap();
            pending.state =
                PendingObservationState::Resolved(ObservationCommitResolution::Recorded(dispatch));
            return Ok(());
        }
        if run.next_event_sequence != u64::try_from(FIRST_RESERVED_EVENT_SEQUENCE).unwrap() {
            return Err(QuantumRunError::EventBudgetExhausted);
        }
        let changed = sqlx::query(
            "UPDATE quantum_run_attempts SET state = 'cancel_requested' \
             WHERE id = ? AND run_id = ? AND state = 'dispatched' AND claim_token_sha256 = ?",
        )
        .bind(dispatch.attempt_id.to_string())
        .bind(dispatch.run_id.to_string())
        .bind(hex_sha256(&dispatch.token))
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(QuantumRunError::StaleCapability);
        }
        append_event(
            &mut transaction,
            &run,
            &dispatch.attempt_id,
            QuantumEventKind::EventBudgetExhausted,
            json!({}),
            &now,
        )
        .await?;
        sqlx::query(
            "INSERT INTO quantum_observation_commits \
             (run_id, attempt_id, ordinal, request_sha256, event_sequence, decision, committed_at) \
             VALUES (?, ?, ?, ?, ?, 'cancel_requested', ?)",
        )
        .bind(dispatch.run_id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .bind(i64::from(ordinal.0.get()))
        .bind(request_sha256.as_str())
        .bind(FIRST_RESERVED_EVENT_SEQUENCE)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        update_active_run(
            &mut transaction,
            &run,
            &dispatch.attempt_id,
            QuantumRunState::CancelRequested,
            false,
            None,
            &now,
        )
        .await?;
        transaction.commit().await?;
        #[cfg(test)]
        if self.take_quantum_ack_loss(super::QuantumAckLoss::Observation) {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                "injected observation acknowledgement loss".into(),
            )));
        }
        let (dispatch, _, _, _) = pending.take_pending()?;
        pending.state = PendingObservationState::Resolved(
            ObservationCommitResolution::CancelRequested(CancelRequestedAttempt {
                run_id: dispatch.run_id,
                attempt_id: dispatch.attempt_id,
                token: dispatch.token,
                revision: dispatch.revision + 1,
                last_event_sequence: u64::try_from(FIRST_RESERVED_EVENT_SEQUENCE).unwrap(),
            }),
        );
        Ok(())
    }

    pub(crate) async fn resolve_quantum_observation(
        &self,
        pending: &mut PendingQuantumObservation,
    ) -> RunResult<()> {
        let (dispatch, ordinal, _, request_sha256) = pending.pending()?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let run = load_run(&mut transaction, &dispatch.run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let commit: Option<(String, i64)> = sqlx::query_as(
            "SELECT decision, event_sequence FROM quantum_observation_commits \
             WHERE run_id = ? AND attempt_id = ? AND ordinal = ?",
        )
        .bind(dispatch.run_id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .bind(i64::from(ordinal.0.get()))
        .fetch_optional(&mut *transaction)
        .await?;
        let resolution = match commit {
            None => {
                validate_dispatch_capability(&mut transaction, &run, dispatch).await?;
                if run.next_event_sequence != dispatch.last_event_sequence + 1 {
                    return Err(QuantumRunError::StaleCapability);
                }
                None
            }
            Some((decision, event_sequence)) => {
                let stored_digest: Option<String> = sqlx::query_scalar(
                    "SELECT request_sha256 FROM quantum_observation_commits \
                     WHERE run_id = ? AND attempt_id = ? AND ordinal = ?",
                )
                .bind(dispatch.run_id.to_string())
                .bind(dispatch.attempt_id.to_string())
                .bind(i64::from(ordinal.0.get()))
                .fetch_one(&mut *transaction)
                .await?;
                if stored_digest.as_deref() != Some(request_sha256.as_str())
                    || u64::try_from(event_sequence).ok() != Some(dispatch.last_event_sequence + 1)
                    || run.revision != dispatch.revision + 1
                {
                    return Err(QuantumRunError::RequestConflict);
                }
                Some(decision)
            }
        };
        transaction.commit().await?;
        let (mut dispatch, ordinal, _, _) = pending.take_pending()?;
        pending.state = PendingObservationState::Resolved(match resolution.as_deref() {
            None => ObservationCommitResolution::Absent(dispatch),
            Some("recorded") => {
                dispatch.revision += 1;
                dispatch.last_event_sequence += 1;
                dispatch.next_observation_ordinal = NonZeroU32::new(ordinal.0.get() + 1).unwrap();
                ObservationCommitResolution::Recorded(dispatch)
            }
            Some("cancel_requested") => {
                ObservationCommitResolution::CancelRequested(CancelRequestedAttempt {
                    run_id: dispatch.run_id,
                    attempt_id: dispatch.attempt_id,
                    token: dispatch.token,
                    revision: dispatch.revision + 1,
                    last_event_sequence: dispatch.last_event_sequence + 1,
                })
            }
            Some(_) => return Err(QuantumRunError::StaleCapability),
        });
        Ok(())
    }

    pub async fn classify_abandoned_quantum_attempts(
        &self,
        current_process: &ProcessInstanceId,
    ) -> RunResult<RecoveryReport> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows = sqlx::query(
            "SELECT a.id, a.run_id, a.state, a.operation, \
             a.resume_checkpoint_namespace, a.resume_checkpoint_id \
             FROM quantum_run_attempts a \
             JOIN quantum_runs r ON r.id = a.run_id AND r.active_attempt_id = a.id \
             WHERE a.state IN ('claimed', 'dispatched', 'cancel_requested') \
             AND a.owner_process_id != ? ORDER BY a.run_id",
        )
        .bind(current_process.to_string())
        .fetch_all(&mut *transaction)
        .await?;
        let mut report = RecoveryReport::default();
        for row in rows {
            let attempt_id: QuantumAttemptId = row.try_get::<String, _>("id")?.parse()?;
            let run_id: QuantumRunId = row.try_get::<String, _>("run_id")?.parse()?;
            let state = QuantumAttemptState::parse(&row.try_get::<String, _>("state")?)?;
            let operation =
                QuantumAttemptOperation::parse(&row.try_get::<String, _>("operation")?)?;
            let resume_checkpoint = match (
                row.try_get::<Option<String>, _>("resume_checkpoint_namespace")?,
                row.try_get::<Option<String>, _>("resume_checkpoint_id")?,
            ) {
                (Some(namespace), Some(checkpoint_id))
                    if operation == QuantumAttemptOperation::Resume =>
                {
                    Some((namespace, checkpoint_id))
                }
                (None, None) if operation != QuantumAttemptOperation::Resume => None,
                _ => {
                    return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                        "abandoned attempt has invalid resume ownership".into(),
                    )));
                }
            };
            let run = load_run(&mut transaction, &run_id).await?;
            let now = chrono::Utc::now().to_rfc3339();
            match state {
                QuantumAttemptState::Claimed => {
                    let changed = sqlx::query(
                        "UPDATE quantum_run_attempts SET state = 'failed_before_dispatch', \
                         finished_at = ? WHERE id = ? AND run_id = ? AND state = 'claimed'",
                    )
                    .bind(&now)
                    .bind(attempt_id.to_string())
                    .bind(run.id.to_string())
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
                    if changed != 1 {
                        return Err(QuantumRunError::StaleCapability);
                    }
                    append_event(
                        &mut transaction,
                        &run,
                        &attempt_id,
                        QuantumEventKind::FailedBeforeDispatch,
                        json!({"reason": "process_restarted_before_dispatch"}),
                        &now,
                    )
                    .await?;
                    update_active_run(
                        &mut transaction,
                        &run,
                        &attempt_id,
                        if resume_checkpoint.is_some() {
                            QuantumRunState::Paused
                        } else {
                            QuantumRunState::Retryable
                        },
                        true,
                        resume_checkpoint
                            .as_ref()
                            .map(|checkpoint| (checkpoint.0.as_str(), checkpoint.1.as_str())),
                        &now,
                    )
                    .await?;
                    report.failed_before_dispatch += 1;
                }
                QuantumAttemptState::Dispatched | QuantumAttemptState::CancelRequested => {
                    let changed = sqlx::query(
                        "UPDATE quantum_run_attempts SET state = 'outcome_unknown', finished_at = ? \
                         WHERE id = ? AND run_id = ? AND state = ?",
                    )
                    .bind(&now)
                    .bind(attempt_id.to_string())
                    .bind(run.id.to_string())
                    .bind(state.as_str())
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
                    if changed != 1 {
                        return Err(QuantumRunError::StaleCapability);
                    }
                    append_event(
                        &mut transaction,
                        &run,
                        &attempt_id,
                        QuantumEventKind::OutcomeUnknown,
                        json!({"reason": "process_restarted_after_dispatch"}),
                        &now,
                    )
                    .await?;
                    update_active_run(
                        &mut transaction,
                        &run,
                        &attempt_id,
                        QuantumRunState::OutcomeUnknown,
                        true,
                        None,
                        &now,
                    )
                    .await?;
                    report.outcome_unknown += 1;
                }
                _ => {
                    return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                        "inactive attempt selected for recovery".into(),
                    )));
                }
            }
        }
        transaction.commit().await?;
        Ok(report)
    }

    pub async fn quantum_run_events(
        &self,
        run_id: &QuantumRunId,
        after: u64,
        limit: NonZeroU16,
    ) -> RunResult<EventPage> {
        if after > u64::try_from(FINAL_RESERVED_EVENT_SEQUENCE).unwrap() || limit.get() > 256 {
            return Err(QuantumRunError::Store(WorkStoreError::InvalidInput(
                "invalid quantum event page",
            )));
        }
        let mut transaction = self.pool.begin().await?;
        let run = load_run(&mut transaction, run_id).await?;
        verify_quantum_run_ledger(&mut transaction, &run).await?;
        let rows = sqlx::query(
            "SELECT run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at \
             FROM quantum_run_events WHERE run_id = ? AND sequence > ? \
             ORDER BY sequence LIMIT ?",
        )
        .bind(run_id.to_string())
        .bind(i64::try_from(after).map_err(|_| {
            QuantumRunError::Store(WorkStoreError::InvalidInput("invalid quantum event page"))
        })?)
        .bind(i64::from(limit.get()))
        .fetch_all(&mut *transaction)
        .await?;
        let mut events = Vec::with_capacity(rows.len());
        let mut previous_sequence = after;
        for row in &rows {
            let event = event_from_row(row)?;
            if event.run_id != *run_id || event.sequence <= previous_sequence {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "quantum event page is out of order".into(),
                )));
            }
            previous_sequence = event.sequence;
            events.push(event);
        }
        let next_after = events.last().map_or(after, |event| event.sequence);
        transaction.commit().await?;
        Ok(EventPage { events, next_after })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::agent::{AgentBuild, build_agent};
    use crate::work_store::{ExecutionIntent, PinnedSandboxImage, SandboxBinding};
    use chrono::{Duration, Utc};
    use quantum_agent_checkpoint::{
        base::{Checkpoint, CheckpointConfig},
        indexmap::IndexMap,
        serde::Typed,
    };
    use quantum_agent_harness::prelude::{
        ChatModel, CompileOpts, Fail, GenericFakeChatModel, Input, ModelInfo, NodeCtx, NodeOut,
        Reducer, RunOpts, START, StateBackend, StateGraph, messages, node_fn,
    };
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
    use std::{collections::BTreeMap, future::Future, pin::Pin, task::Poll};

    #[test]
    fn claim_and_replay_share_exact_request_digest_bytes_for_every_operation() {
        let input = Sha256Digest::of_bytes(b"exact invocation request bytes");
        let resume_value = Sha256Digest::of_bytes(b"resume value");
        let cases = [
            (QuantumAttemptOperation::Start, None, None),
            (QuantumAttemptOperation::Retry, None, None),
            (
                QuantumAttemptOperation::Resume,
                Some(("worker".to_owned(), "checkpoint-7".to_owned())),
                Some(resume_value),
            ),
        ];
        for (operation, checkpoint, resume_value_sha256) in cases {
            let checkpoint_ref = checkpoint
                .as_ref()
                .map(|(namespace, id)| (namespace.as_str(), id.as_str()));
            let digest = request_digest_components(
                operation,
                checkpoint_ref,
                resume_value_sha256.as_ref(),
                &input,
            )
            .unwrap();
            let attempt = QuantumAttempt {
                id: QuantumAttemptId::new(),
                run_id: QuantumRunId::new(),
                ordinal: 1,
                operation,
                request_id: RunRequestId::new(),
                request_sha256: digest,
                owner_process_id: ProcessInstanceId::new(),
                resume_checkpoint: checkpoint,
                resume_value_sha256,
                state: QuantumAttemptState::Claimed,
                claimed_at: chrono::Utc::now().to_rfc3339(),
                dispatched_at: None,
                finished_at: None,
            };
            validate_replay_request(
                &attempt,
                &input,
                operation,
                attempt.resume_value_sha256.as_ref(),
            )
            .unwrap();
            assert!(matches!(
                validate_replay_request(
                    &attempt,
                    &Sha256Digest::of_bytes(b"different request bytes"),
                    operation,
                    attempt.resume_value_sha256.as_ref(),
                ),
                Err(QuantumRunError::RequestConflict)
            ));
        }
    }

    pub(crate) struct Fixture {
        pub(crate) _home: tempfile::TempDir,
        pub(crate) store: WorkStore,
        pub(crate) authorization: BoundSandboxAuthorization,
        pub(crate) graph: RunGraphPin,
    }

    struct FailingChatModel;

    impl ChatModel for FailingChatModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<std::result::Result<Value, Fail>> {
            Box::pin(async { Err(Fail::Py("RuntimeError", "expected graph failure".into())) })
        }
    }

    fn real_graph(model: std::sync::Arc<dyn ChatModel>) -> quantum_agent_harness::prelude::Graph {
        build_agent(AgentBuild {
            model,
            role: "decepticon".into(),
            system_prompt: "Quiescent saver test".into(),
            backend: std::sync::Arc::new(StateBackend),
            subagents: vec![],
            tools: vec![],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap()
    }

    fn interrupting_graph() -> quantum_agent_harness::prelude::Graph {
        let mut graph = StateGraph::new([("answer", Reducer::Last)]);
        graph
            .add_node(
                "pause",
                node_fn(|_, context: NodeCtx| async move {
                    let answer = context.interrupt(json!({"kind": "operator_review"}))?;
                    Ok(NodeOut::Value(json!({"answer": *answer})))
                }),
            )
            .unwrap();
        graph.add_edge(START, "pause").unwrap();
        graph.compile(CompileOpts::default()).unwrap()
    }

    pub(crate) async fn fixture() -> Fixture {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("quantum-fixture", "Assess example.test")
            .await
            .unwrap();
        sqlx::query("UPDATE works SET state = 'approved' WHERE id = ?")
            .bind(work.id.as_str())
            .execute(&store.pool)
            .await
            .unwrap();
        let owner_nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(work.id.as_str())
            .fetch_one(&store.pool)
            .await
            .unwrap();
        let intent_id = Uuid::new_v4().to_string();
        let candidate_id = Uuid::new_v4().to_string();
        let turn_id = Uuid::new_v4().to_string();
        let operator_action_id = Uuid::new_v4().to_string();
        let roe_sha256 = "11".repeat(32);
        let policy_sha256 = "22".repeat(32);
        let effective_policy_sha256 = "33".repeat(32);
        let binding_digest = "44".repeat(32);
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO roe_candidates \
             (id, work_id, version, turn_id, turn_sequence, document, document_sha256, \
              policy_sha256, created_at) VALUES (?, ?, 1, ?, 1, X'010203', ?, ?, ?)",
        )
        .bind(&candidate_id)
        .bind(work.id.as_str())
        .bind(&turn_id)
        .bind(&roe_sha256)
        .bind(&policy_sha256)
        .bind(&now)
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO roe_approvals \
             (work_id, candidate_id, candidate_version, turn_id, turn_sequence, document, \
              document_sha256, policy_sha256, approved_at, operator_id, operator_action_id) \
             VALUES (?, ?, 1, ?, 1, X'010203', ?, ?, ?, 'operator', ?)",
        )
        .bind(work.id.as_str())
        .bind(&candidate_id)
        .bind(&turn_id)
        .bind(&roe_sha256)
        .bind(&policy_sha256)
        .bind(&now)
        .bind(&operator_action_id)
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO roe_publications (work_id, state, updated_at) VALUES (?, 'approved', ?)",
        )
        .bind(work.id.as_str())
        .bind(&now)
        .execute(&store.pool)
        .await
        .unwrap();
        let image = PinnedSandboxImage::parse(&format!(
            "registry.example/decepticon@sha256:{}",
            "55".repeat(32)
        ))
        .unwrap();
        sqlx::query(
            "INSERT INTO execution_intents \
             (id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
              turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, \
              sandbox_image, created_at) VALUES (?, ?, 'intent-request', ?, ?, 1, ?, 1, ?, ?, ?, ?, ?)",
        )
        .bind(&intent_id)
        .bind(work.id.as_str())
        .bind(&owner_nonce)
        .bind(&candidate_id)
        .bind(&turn_id)
        .bind(&operator_action_id)
        .bind(&roe_sha256)
        .bind(&policy_sha256)
        .bind(image.as_str())
        .bind(&now)
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sandbox_reconciliations \
             (work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at) \
             VALUES (?, ?, 'reconciling', ?, NULL, ?, ?)",
        )
        .bind(work.id.as_str())
        .bind(&intent_id)
        .bind(Uuid::new_v4().to_string())
        .bind(&now)
        .bind(&now)
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sandbox_bindings \
             (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
              runtime_generation, effective_policy_version, effective_policy_sha256, \
              image_evidence, binding_digest, admitted_at) \
             VALUES (?, ?, 'workspace-id', 'workspace-name', ?, 'sandbox-name', \
              'runtime-generation', 1, ?, 'image-evidence', ?, ?)",
        )
        .bind(work.id.as_str())
        .bind(&intent_id)
        .bind(Uuid::new_v4().to_string())
        .bind(&effective_policy_sha256)
        .bind(&binding_digest)
        .bind(&now)
        .execute(&store.pool)
        .await
        .unwrap();
        let intent = ExecutionIntent {
            id: intent_id.clone(),
            work_id: work.id.clone(),
            client_request_id: "intent-request".into(),
            owner_nonce,
            candidate_id,
            candidate_version: 1,
            turn_id,
            turn_sequence: 1,
            operator_action_id,
            roe_sha256,
            policy_sha256,
            sandbox_image: image,
            created_at: now.clone(),
        };
        let binding = SandboxBinding {
            work_id: work.id,
            intent_id,
            workspace_id: "workspace-id".into(),
            workspace_name: "workspace-name".into(),
            sandbox_id: sqlx::query_scalar("SELECT sandbox_id FROM sandbox_bindings LIMIT 1")
                .fetch_one(&store.pool)
                .await
                .unwrap(),
            sandbox_name: "sandbox-name".into(),
            runtime_generation: "runtime-generation".into(),
            effective_policy_version: 1,
            effective_policy_sha256,
            image_evidence: Some("image-evidence".into()),
            binding_digest,
            admitted_at: now.clone(),
        };
        let sampled_at = Utc::now();
        let authorization = BoundSandboxAuthorization {
            intent,
            binding,
            canonical_workspace: home.path().join("workspace"),
            roe_document: vec![1, 2, 3],
            sampled_at,
            authorized_from: sampled_at - Duration::minutes(1),
            expires_at: sampled_at + Duration::hours(1),
        };
        Fixture {
            _home: home,
            store,
            authorization,
            graph: RunGraphPin::new("work_v1", Sha256Digest::of_bytes(b"graph-v1")).unwrap(),
        }
    }

    fn claimed(decision: ClaimDecision) -> AttemptClaim {
        match decision {
            ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected claim, got {other:?}"),
        }
    }

    async fn commit_dispatch(
        store: &WorkStore,
        claim: AttemptClaim,
    ) -> RunResult<DispatchedAttempt> {
        let mut pending = claim.into_pending_dispatch();
        store.commit_quantum_dispatch(&mut pending).await
    }

    async fn commit_observation(
        store: &WorkStore,
        dispatch: DispatchedAttempt,
        observation: DurableQuantumObservation,
    ) -> RunResult<ObservationCommitResolution> {
        let mut pending = dispatch.prepare_observation(observation)?;
        store.commit_quantum_observation(&mut pending).await?;
        pending.finish()
    }

    async fn commit_terminal(
        store: &WorkStore,
        authority: TerminalAuthority,
        intent: TerminalIntent,
    ) -> RunResult<QuantumRun> {
        let mut pending = authority.prepare_terminal(intent)?;
        store.commit_quantum_terminal(&mut pending).await?;
        match pending.finish()? {
            TerminalCommitResolution::Closed(run) => Ok(*run),
            TerminalCommitResolution::Active(_) => Err(QuantumRunError::StaleCapability),
        }
    }

    #[tokio::test]
    async fn durable_request_replay_is_one_verified_terminal_snapshot() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let request_id = RunRequestId::new();
        let request_bytes = Sha256Digest::of_bytes(b"completed request bytes");
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &request_id,
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &request_bytes,
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let completed = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Completed,
        )
        .await
        .unwrap();

        let replay = fixture
            .store
            .quantum_request_replay_snapshot(
                &run.id,
                &request_id,
                &request_bytes,
                QuantumAttemptOperation::Start,
                None,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replay.run, completed);
        assert_eq!(replay.attempt.state, QuantumAttemptState::Completed);
        assert_eq!(
            replay.terminal_event.kind,
            QuantumEventKind::AttemptCompleted
        );
        assert!(replay.checkpoint.is_none());
        assert!(matches!(
            fixture
                .store
                .quantum_request_replay_snapshot(
                    &run.id,
                    &request_id,
                    &Sha256Digest::of_bytes(b"conflicting request bytes"),
                    QuantumAttemptOperation::Start,
                    None,
                )
                .await,
            Err(QuantumRunError::RequestConflict)
        ));
        allow_event_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = '{\"corrupt\":true}' \
             WHERE run_id = ? AND attempt_id = ? AND kind = 'attempt_completed'",
        )
        .bind(run.id.to_string())
        .bind(replay.attempt.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        assert!(
            fixture
                .store
                .quantum_request_replay_snapshot(
                    &run.id,
                    &request_id,
                    &request_bytes,
                    QuantumAttemptOperation::Start,
                    None,
                )
                .await
                .is_err(),
            "durable replay must reject a corrupted ledger snapshot"
        );
    }

    async fn commit_attestation(
        store: &WorkStore,
        active: super::super::quantum_saver::ActiveQuantumSaver,
        dispatch: DispatchedAttempt,
        selection: super::super::quantum_saver::QuantumCheckpointSelection,
        observed_event_sequence: u64,
    ) -> RunResult<(
        DispatchedAttempt,
        super::super::quantum_saver::AttestedQuantumCheckpoint,
    )> {
        let mut pending = super::super::quantum_saver::PendingQuantumAttestation::begin(
            active,
            dispatch,
            selection,
            observed_event_sequence,
        );
        store.commit_quantum_attestation(&mut pending).await?;
        Ok(pending.finish()?.into_parts())
    }

    async fn active_start_saver(
        fixture: &Fixture,
        run: &QuantumRun,
        input: &[u8],
    ) -> (
        super::super::quantum_saver::ActiveQuantumSaver,
        DispatchedAttempt,
    ) {
        let prepared = fixture.store.prepare_quantum_saver(run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(input),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        (active, dispatch)
    }

    async fn attest_root_checkpoint(
        fixture: &Fixture,
        run: &QuantumRun,
        active: super::super::quantum_saver::ActiveQuantumSaver,
        dispatch: DispatchedAttempt,
        checkpoint_id: &str,
        observed_event_sequence: u64,
    ) -> (
        DispatchedAttempt,
        super::super::quantum_saver::AttestedQuantumCheckpoint,
    ) {
        active
            .saver()
            .put_checkpoint(
                &CheckpointConfig::new(&run.checkpoint_thread_id, "", None),
                Checkpoint {
                    id: checkpoint_id.into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        commit_attestation(
            &fixture.store,
            active,
            dispatch,
            super::super::quantum_saver::QuantumCheckpointSelection::new(
                "",
                checkpoint_id,
                BTreeMap::from([("".into(), checkpoint_id.into())]),
            )
            .unwrap(),
            observed_event_sequence,
        )
        .await
        .unwrap()
    }

    async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
        std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
    }

    async fn block_next_commit(
        store: &WorkStore,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered_sender, entered_receiver) = std::sync::mpsc::channel();
        let (release_sender, release_receiver) = std::sync::mpsc::channel();
        let mut connection = store.pool.acquire().await.unwrap();
        connection
            .lock_handle()
            .await
            .unwrap()
            .set_commit_hook(move || {
                entered_sender.send(()).unwrap();
                release_receiver.recv().unwrap();
                true
            });
        drop(connection);
        (entered_receiver, release_sender)
    }

    async fn remove_commit_hook(store: &WorkStore) {
        let mut connection = store.pool.acquire().await.unwrap();
        connection.lock_handle().await.unwrap().remove_commit_hook();
    }

    async fn fixture_with_recorded_observation() -> (Fixture, QuantumRun, DispatchedAttempt) {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"observation-corruption"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let recorded = commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::AssistantText {
                text: "recorded".into(),
                truncated: false,
            },
        )
        .await
        .unwrap();
        let ObservationCommitResolution::Recorded(dispatch) = recorded else {
            panic!("ordinary observation did not retain dispatch authority")
        };
        (fixture, run, dispatch)
    }

    async fn allow_observation_commit_mutation(store: &WorkStore) {
        sqlx::query("DROP TRIGGER quantum_observation_commits_no_update")
            .execute(&store.pool)
            .await
            .unwrap();
    }

    async fn restore_observation_commit_immutability(store: &WorkStore) {
        sqlx::query(
            "CREATE TRIGGER quantum_observation_commits_no_update \
             BEFORE UPDATE ON quantum_observation_commits \
             BEGIN SELECT RAISE(ABORT, 'quantum observation commits are immutable'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancelled_dispatch_commit_retains_exact_resolution_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancelled-dispatch"),
                )
                .await
                .unwrap(),
        );
        let attempt_id = claim.attempt_id.clone();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut pending = claim.into_pending_dispatch();
        let mut commit = Box::pin(fixture.store.commit_quantum_dispatch(&mut pending));

        while commit_entered.try_recv().is_err() {
            assert!(
                poll_once(commit.as_mut()).await.is_pending(),
                "dispatch returned before the SQLite commit barrier"
            );
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let stored = observer.quantum_run(&run.id).await.unwrap().unwrap();
            if stored.state == QuantumRunState::Running {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        let resolved = observer.resolve_quantum_dispatch(&mut pending).await;
        let QuantumDispatchResolution::Dispatched(dispatch) = resolved.unwrap() else {
            panic!("durable dispatch did not resolve to dispatch authority")
        };
        assert_eq!(dispatch.attempt_id(), &attempt_id);
    }

    #[tokio::test]
    async fn combined_fresh_dispatch_retains_claim_and_saver_after_commit_ack_loss() {
        use crate::work_store::{InvocationDispatchResolution, PreparedInvocationClaim};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let saver = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"combined-fresh"),
                )
                .await
                .unwrap(),
        );
        let mut pending = PreparedInvocationClaim::Fresh {
            claim,
            saver: Box::new(saver),
        }
        .into_pending_dispatch();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_invocation_dispatch(&mut pending));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            if observer
                .quantum_run(&run.id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.state == QuantumRunState::Running)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .resolve_invocation_dispatch(&mut pending)
            .await
            .unwrap();
        let InvocationDispatchResolution::Dispatched {
            dispatch,
            saver: _active,
        } = pending.finish().unwrap()
        else {
            panic!("combined resolver did not return dispatch and active saver")
        };
        assert_eq!(dispatch.run_id(), &run.id);
        assert!(
            pending.finish().is_err(),
            "combined authority extracts once"
        );
    }

    #[tokio::test]
    async fn combined_resume_dispatch_retains_verified_saver_after_commit_ack_loss() {
        use crate::work_store::{InvocationDispatchResolution, PreparedInvocationClaim};

        let fixture = fixture().await;
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;
        let claim = verified_resume_claim(&fixture, &paused, &receipt).await;
        let mut pending = PreparedInvocationClaim::Resume(claim).into_pending_dispatch();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_invocation_dispatch(&mut pending));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            if observer
                .quantum_run(&paused.id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.state == QuantumRunState::Running)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .resolve_invocation_dispatch(&mut pending)
            .await
            .unwrap();
        assert!(matches!(
            pending.finish().unwrap(),
            InvocationDispatchResolution::Dispatched { .. }
        ));
    }

    #[tokio::test]
    async fn combined_rejection_retains_exact_closed_resolution_after_commit_ack_loss() {
        use crate::work_store::{
            InvocationDispatchResolution, PreDispatchFailure, PreparedInvocationClaim,
        };

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let saver = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"combined-rejection"),
                )
                .await
                .unwrap(),
        );
        let mut pending = PreparedInvocationClaim::Fresh {
            claim,
            saver: Box::new(saver),
        }
        .into_pending_dispatch();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit =
            Box::pin(fixture.store.commit_invocation_rejection(
                &mut pending,
                PreDispatchFailure::RuntimeAuthorization,
            ));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            if observer
                .quantum_run(&run.id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.state == QuantumRunState::Retryable)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        assert!(matches!(
            observer
                .commit_invocation_rejection(&mut pending, PreDispatchFailure::GraphResolution,)
                .await,
            Err(QuantumRunError::RequestConflict)
        ));
        observer
            .resolve_invocation_rejection(&mut pending)
            .await
            .unwrap();
        let InvocationDispatchResolution::Closed = pending.finish().unwrap() else {
            panic!("rejection did not resolve as closed")
        };
        let closed = observer.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(closed.state, QuantumRunState::Retryable);
    }

    #[tokio::test]
    async fn rejection_resolution_never_accepts_dispatched_outcome_unknown() {
        use crate::work_store::{PreDispatchFailure, PreparedInvocationClaim};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let saver = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let process = ProcessInstanceId::new();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &process,
                    &Sha256Digest::of_bytes(b"rejection-after-dispatch"),
                )
                .await
                .unwrap(),
        );
        let mut pending = PreparedInvocationClaim::Fresh {
            claim,
            saver: Box::new(saver),
        }
        .into_pending_dispatch();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_invocation_dispatch(&mut pending));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            if observer
                .quantum_run(&run.id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.state == QuantumRunState::Running)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .classify_abandoned_quantum_attempts(&ProcessInstanceId::new())
            .await
            .unwrap();
        assert!(
            observer
                .commit_invocation_rejection(
                    &mut pending,
                    PreDispatchFailure::RuntimeAuthorization,
                )
                .await
                .is_err()
        );
        assert!(
            observer
                .resolve_invocation_rejection(&mut pending)
                .await
                .is_err(),
            "post-dispatch outcome unknown is not a pre-dispatch rejection"
        );
    }

    #[tokio::test]
    async fn cancelled_observation_commit_retains_exact_resolution_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancelled-observation"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let mut pending = dispatch
            .prepare_observation(DurableQuantumObservation::AssistantText {
                text: "committed".into(),
                truncated: false,
            })
            .unwrap();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_quantum_observation(&mut pending));

        while commit_entered.try_recv().is_err() {
            assert!(
                poll_once(commit.as_mut()).await.is_pending(),
                "observation returned before the SQLite commit barrier"
            );
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM quantum_observation_commits WHERE run_id = ?",
            )
            .bind(run.id.to_string())
            .fetch_one(&observer.pool)
            .await
            .unwrap();
            if count == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .resolve_quantum_observation(&mut pending)
            .await
            .unwrap();
        assert!(matches!(
            pending.finish().unwrap(),
            ObservationCommitResolution::Recorded(_)
        ));
    }

    #[tokio::test]
    async fn cancelled_cancel_and_terminal_commits_retain_exact_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancel-terminal-authority"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();

        let mut pending_cancel = dispatch.prepare_cancel(CancelReason::Operator).unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_quantum_cancel(&mut pending_cancel));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let stored = observer.quantum_run(&run.id).await.unwrap().unwrap();
            if stored.state == QuantumRunState::CancelRequested {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .resolve_quantum_cancel(&mut pending_cancel)
            .await
            .unwrap();
        let CancelCommitResolution::Requested(cancel) = pending_cancel.finish().unwrap() else {
            panic!("durable cancel did not retain cancelling authority")
        };

        let mut pending_terminal = TerminalAuthority::Cancelling(cancel)
            .prepare_terminal(TerminalIntent::Cancelled)
            .unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_quantum_terminal(&mut pending_terminal));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let stored = observer.quantum_run(&run.id).await.unwrap().unwrap();
            if stored.state == QuantumRunState::Cancelled {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        observer
            .resolve_quantum_terminal(&mut pending_terminal)
            .await
            .unwrap();
        let TerminalCommitResolution::Closed(closed) = pending_terminal.finish().unwrap() else {
            panic!("durable terminal event did not retain the closed run")
        };
        assert_eq!(closed.state, QuantumRunState::Cancelled);
    }

    #[tokio::test]
    async fn queue_saturation_has_a_distinct_durable_cancel_reason() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"queue-saturation-reason"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let mut pending = dispatch
            .prepare_cancel(CancelReason::ObservationQueueSaturated)
            .unwrap();
        fixture
            .store
            .commit_quantum_cancel(&mut pending)
            .await
            .unwrap();
        assert!(matches!(
            pending.finish().unwrap(),
            CancelCommitResolution::Requested(_)
        ));
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, NonZeroU16::new(10).unwrap())
            .await
            .unwrap();
        let cancel = events.events.last().unwrap();
        assert_eq!(cancel.kind, QuantumEventKind::CancelRequested);
        assert_eq!(
            cancel.payload,
            json!({"reason": "observation_queue_saturated"})
        );
    }

    #[tokio::test]
    async fn cancel_commit_barrier_precedes_the_graph_return_marker() {
        use crate::quantum_invocation::{GraphCancelOrder, OwnerAuthority, request_cancel};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancel-return-order"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let order = std::sync::Arc::new(tokio::sync::Mutex::new(GraphCancelOrder::Running));
        let owner_order = order.clone();
        let store = fixture.store.clone();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let owner = tokio::spawn(async move {
            let mut marker = owner_order.lock().await;
            let authority = request_cancel(
                &store,
                OwnerAuthority::Running(dispatch),
                CancelReason::Operator,
            )
            .await
            .unwrap();
            if *marker == GraphCancelOrder::Running {
                *marker = GraphCancelOrder::CancelCommittedBeforeReturn;
            }
            authority
        });
        while commit_entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        let runner_order = order.clone();
        let mut runner = tokio::spawn(async move {
            let mut marker = runner_order.lock().await;
            if *marker == GraphCancelOrder::Running {
                *marker = GraphCancelOrder::ReturnedBeforeCancel;
            }
            *marker
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut runner)
                .await
                .is_err(),
            "graph return marker crossed an unresolved cancel COMMIT"
        );
        release_commit.send(()).unwrap();
        assert!(matches!(
            owner.await.unwrap(),
            OwnerAuthority::Cancelling(_)
        ));
        assert_eq!(
            runner.await.unwrap(),
            GraphCancelOrder::CancelCommittedBeforeReturn
        );
        remove_commit_hook(&fixture.store).await;
    }

    #[tokio::test]
    async fn saver_failure_closes_unknown_without_graph_stop_or_manifest() {
        use crate::quantum_invocation::{
            GraphCancelOrder, OwnerAuthority, QuantumInvocationResult, finish_graph_invocation,
        };
        use crate::work_store::QuantumSaverInvocation;

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"saver-failure-no-stop"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let (status, _) = tokio::sync::watch::channel(
            crate::quantum_invocation::QuantumInvocationStatus::Running {
                durable_event_sequence: dispatch.last_event_sequence(),
            },
        );
        let result = finish_graph_invocation(
            &fixture.store,
            OwnerAuthority::Running(dispatch),
            QuantumSaverInvocation {
                graph: Ok(()),
                saver: Err(WorkStoreError::InvalidStoredState(
                    "injected saver poison".into(),
                )),
            },
            GraphCancelOrder::ReturnedBeforeCancel,
            status,
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            QuantumInvocationResult::OutcomeUnknown { .. }
        ));
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, NonZeroU16::new(10).unwrap())
            .await
            .unwrap();
        assert!(!events.events.iter().any(|event| {
            event.kind == QuantumEventKind::Observation
                && event.payload.get("kind").and_then(Value::as_str) == Some("graph_stopped")
        }));
        let manifests: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM quantum_saver_manifests WHERE run_id = ?")
                .bind(run.id.to_string())
                .fetch_one(&fixture.store.pool)
                .await
                .unwrap();
        assert_eq!(manifests, 0);
    }

    #[tokio::test]
    async fn invocation_wrappers_resolve_every_injected_commit_ack_loss() {
        use crate::quantum_invocation::{
            OwnerAuthority, ProjectedEvent, close_terminal, commit_graph_stop, commit_projection,
            dispatch_claim, reject_claim, request_cancel,
        };
        use crate::work_store::{PreDispatchFailure, PreparedInvocationClaim};

        let primary_fixture = fixture().await;
        let run = primary_fixture
            .store
            .ensure_quantum_run(&primary_fixture.authorization, &primary_fixture.graph)
            .await
            .unwrap();
        let saver = primary_fixture
            .store
            .prepare_quantum_saver(&run)
            .await
            .unwrap();
        let claim = claimed(
            primary_fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"wrapper-ack-loss"),
                )
                .await
                .unwrap(),
        );
        primary_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Dispatch);
        let (dispatch, active) = dispatch_claim(
            &primary_fixture.store,
            PreparedInvocationClaim::Fresh {
                claim,
                saver: Box::new(saver),
            }
            .into_pending_dispatch(),
        )
        .await
        .unwrap();
        active.close_for_attestation().await.unwrap();

        primary_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Observation);
        let authority = commit_projection(
            &primary_fixture.store,
            dispatch,
            ProjectedEvent::Interrupted {
                count: 1,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            },
        )
        .await
        .unwrap();
        let OwnerAuthority::Running(dispatch) = authority else {
            panic!("ordinary projection unexpectedly cancelled")
        };
        primary_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Cancel);
        let authority = request_cancel(
            &primary_fixture.store,
            OwnerAuthority::Running(dispatch),
            CancelReason::Operator,
        )
        .await
        .unwrap();
        let OwnerAuthority::Cancelling(cancel) = authority else {
            panic!("cancel acknowledgement did not resolve")
        };
        primary_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Terminal);
        let closed = close_terminal(
            &primary_fixture.store,
            TerminalAuthority::Cancelling(cancel),
            TerminalIntent::OutcomeUnknown {
                reason: "ack_loss_test".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(closed.state, QuantumRunState::OutcomeUnknown);

        let stop_fixture = fixture().await;
        let stop_run = stop_fixture
            .store
            .ensure_quantum_run(&stop_fixture.authorization, &stop_fixture.graph)
            .await
            .unwrap();
        let stop_claim = claimed(
            stop_fixture
                .store
                .claim_quantum_attempt(
                    &stop_run.id,
                    stop_run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"graph-stop-ack-loss"),
                )
                .await
                .unwrap(),
        );
        let stop_dispatch = commit_dispatch(&stop_fixture.store, stop_claim)
            .await
            .unwrap();
        stop_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Observation);
        assert!(matches!(
            commit_graph_stop(
                &stop_fixture.store,
                stop_dispatch,
                DurableGraphOutcome::Completed,
            )
            .await,
            Ok(ObservationCommitResolution::Recorded(_))
        ));

        let reject_fixture = fixture().await;
        let reject_run = reject_fixture
            .store
            .ensure_quantum_run(&reject_fixture.authorization, &reject_fixture.graph)
            .await
            .unwrap();
        let reject_saver = reject_fixture
            .store
            .prepare_quantum_saver(&reject_run)
            .await
            .unwrap();
        let reject = claimed(
            reject_fixture
                .store
                .claim_quantum_attempt(
                    &reject_run.id,
                    reject_run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"rejection-ack-loss"),
                )
                .await
                .unwrap(),
        );
        reject_fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Rejection);
        reject_claim(
            &reject_fixture.store,
            PreparedInvocationClaim::Fresh {
                claim: reject,
                saver: Box::new(reject_saver),
            }
            .into_pending_dispatch(),
            PreDispatchFailure::GraphResolution,
        )
        .await
        .unwrap();
        assert_eq!(
            reject_fixture
                .store
                .quantum_run(&reject_run.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            QuantumRunState::Retryable
        );
    }

    #[tokio::test]
    async fn invocation_wrappers_bound_persistent_precommit_absence() {
        use crate::quantum_invocation::{
            OwnerAuthority, close_terminal, commit_graph_stop, dispatch_claim, reject_claim,
            request_cancel,
        };
        use crate::work_store::{PreDispatchFailure, PreparedInvocationClaim};

        async fn before_deadline<T>(future: impl std::future::Future<Output = T>) -> T {
            tokio::time::timeout(std::time::Duration::from_secs(5), future)
                .await
                .expect("persistent pre-commit absence exceeded the retry deadline")
        }

        async fn fresh_claim(fixture: &Fixture, run: &QuantumRun, label: &[u8]) -> AttemptClaim {
            claimed(
                fixture
                    .store
                    .claim_quantum_attempt(
                        &run.id,
                        run.revision,
                        &RunRequestId::new(),
                        ClaimOperation::Start,
                        &ProcessInstanceId::new(),
                        &Sha256Digest::of_bytes(label),
                    )
                    .await
                    .unwrap(),
            )
        }

        let dispatch_fixture = fixture().await;
        let dispatch_run = dispatch_fixture
            .store
            .ensure_quantum_run(&dispatch_fixture.authorization, &dispatch_fixture.graph)
            .await
            .unwrap();
        let dispatch_saver = dispatch_fixture
            .store
            .prepare_quantum_saver(&dispatch_run)
            .await
            .unwrap();
        let dispatch_claimed =
            fresh_claim(&dispatch_fixture, &dispatch_run, b"bounded-dispatch").await;
        for _ in 0..3 {
            dispatch_fixture
                .store
                .arm_quantum_ack_loss(super::super::QuantumAckLoss::DispatchPreCommit);
        }
        assert!(matches!(
            before_deadline(dispatch_claim(
                &dispatch_fixture.store,
                PreparedInvocationClaim::Fresh {
                    claim: dispatch_claimed,
                    saver: Box::new(dispatch_saver),
                }
                .into_pending_dispatch(),
            ))
            .await,
            Err(crate::quantum_invocation::QuantumInvocationError::DurableState)
        ));

        let reject_fixture = fixture().await;
        let reject_run = reject_fixture
            .store
            .ensure_quantum_run(&reject_fixture.authorization, &reject_fixture.graph)
            .await
            .unwrap();
        let reject_saver = reject_fixture
            .store
            .prepare_quantum_saver(&reject_run)
            .await
            .unwrap();
        let reject_claimed = fresh_claim(&reject_fixture, &reject_run, b"bounded-reject").await;
        for _ in 0..3 {
            reject_fixture
                .store
                .arm_quantum_ack_loss(super::super::QuantumAckLoss::RejectionPreCommit);
        }
        assert!(matches!(
            before_deadline(reject_claim(
                &reject_fixture.store,
                PreparedInvocationClaim::Fresh {
                    claim: reject_claimed,
                    saver: Box::new(reject_saver),
                }
                .into_pending_dispatch(),
                PreDispatchFailure::GraphResolution,
            ))
            .await,
            Err(crate::quantum_invocation::QuantumInvocationError::DurableState)
        ));

        for (label, transition) in [
            (
                b"bounded-cancel".as_slice(),
                super::super::QuantumAckLoss::CancelPreCommit,
            ),
            (
                b"bounded-terminal".as_slice(),
                super::super::QuantumAckLoss::TerminalPreCommit,
            ),
            (
                b"bounded-stop".as_slice(),
                super::super::QuantumAckLoss::ObservationPreCommit,
            ),
        ] {
            let fixture = fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let claim = fresh_claim(&fixture, &run, label).await;
            let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
            for _ in 0..3 {
                fixture.store.arm_quantum_ack_loss(transition);
            }
            let result = before_deadline(async {
                match transition {
                    super::super::QuantumAckLoss::CancelPreCommit => request_cancel(
                        &fixture.store,
                        OwnerAuthority::Running(dispatch),
                        CancelReason::Operator,
                    )
                    .await
                    .map(|_| ()),
                    super::super::QuantumAckLoss::TerminalPreCommit => close_terminal(
                        &fixture.store,
                        TerminalAuthority::Running(dispatch),
                        TerminalIntent::Completed,
                    )
                    .await
                    .map(|_| ()),
                    super::super::QuantumAckLoss::ObservationPreCommit => {
                        commit_graph_stop(&fixture.store, dispatch, DurableGraphOutcome::Completed)
                            .await
                            .map(|_| ())
                    }
                    _ => unreachable!(),
                }
            })
            .await;
            assert!(matches!(
                result,
                Err(crate::quantum_invocation::QuantumInvocationError::DurableState)
            ));
        }
    }

    #[tokio::test]
    async fn paused_terminal_resolution_requires_the_exact_pending_receipt() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"paused-terminal").await;
        let (dispatch, checkpoint) =
            attest_root_checkpoint(&fixture, &run, active, dispatch, "pause-1", 2).await;
        let mut pending = TerminalAuthority::Running(dispatch)
            .prepare_terminal(TerminalIntent::Paused(Box::new(
                checkpoint.receipt().clone(),
            )))
            .unwrap();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(fixture.store.commit_quantum_terminal(&mut pending));
        while commit_entered.try_recv().is_err() {
            assert!(poll_once(commit.as_mut()).await.is_pending());
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let stored = observer.quantum_run(&run.id).await.unwrap().unwrap();
            if stored.state == QuantumRunState::Paused {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        let PendingTerminalState::Indeterminate {
            intent: TerminalIntent::Paused(receipt),
            ..
        } = &mut pending.state
        else {
            panic!("terminal commit did not retain indeterminate authority")
        };
        receipt.metadata_sha256 = Sha256Digest::of_bytes(b"forged-metadata");

        assert!(matches!(
            observer.resolve_quantum_terminal(&mut pending).await,
            Err(QuantumRunError::CheckpointConflict | QuantumRunError::RequestConflict)
        ));
    }

    #[tokio::test]
    async fn real_graph_seal_ack_loss_resolves_one_current_attempt_frontier() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"real-graph").await;
        let graph = real_graph(std::sync::Arc::new(GenericFakeChatModel::new([json!(
            "ready"
        )])));
        let invocation = active
            .invoke_compiled(
                std::sync::Arc::new(graph),
                Input::Value(json!({"messages": [messages::human("hello", None)]})),
                RunOpts::default(),
                |_| {},
            )
            .await;

        assert!(invocation.graph.is_ok());
        let quiescent = invocation.saver.unwrap();
        assert!(!quiescent.current_outputs().is_empty());
        let dispatch = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::GraphStopped {
                outcome: DurableGraphOutcome::Completed,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::Recorded(dispatch) => dispatch,
            other => panic!("graph stop was not recorded: {other:?}"),
        };
        fixture
            .store
            .arm_quantum_ack_loss(super::super::QuantumAckLoss::Seal);
        let sealed = crate::quantum_invocation::seal_invocation(
            &fixture.store,
            quiescent,
            dispatch,
            DurableGraphOutcome::Completed,
        )
        .await
        .unwrap();
        assert!(matches!(
            sealed,
            super::super::quantum_saver::SealedQuantumInvocation::Checkpointed(_)
        ));
        let (manifest_count, selected_count): (i64, i64) = sqlx::query_as(
            "SELECT \
             (SELECT COUNT(*) FROM quantum_saver_manifests WHERE run_id = ?), \
             (SELECT COUNT(*) FROM quantum_saver_manifest_entries \
              WHERE run_id = ? AND role = 'selected')",
        )
        .bind(run.id.to_string())
        .bind(run.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(
            manifest_count, 1,
            "seal resolution must not duplicate a manifest"
        );
        assert_eq!(
            selected_count, 1,
            "seal resolution must preserve one exact selected frontier"
        );
    }

    #[tokio::test]
    async fn root_interrupt_closes_the_durable_run_as_paused() {
        use crate::quantum_invocation::{
            GraphCancelOrder, OwnerAuthority, QuantumInvocationResult, QuantumInvocationStatus,
            finish_graph_invocation,
        };

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"root-interrupt").await;
        let invocation = active
            .invoke_compiled(
                std::sync::Arc::new(interrupting_graph()),
                Input::Value(json!({})),
                RunOpts::default(),
                |_| {},
            )
            .await;
        let (status, _) = tokio::sync::watch::channel(QuantumInvocationStatus::Running {
            durable_event_sequence: dispatch.last_event_sequence(),
        });

        let result = finish_graph_invocation(
            &fixture.store,
            OwnerAuthority::Running(dispatch),
            invocation,
            GraphCancelOrder::ReturnedBeforeCancel,
            status,
        )
        .await
        .unwrap();
        let QuantumInvocationResult::Paused {
            run: paused,
            checkpoint,
        } = result
        else {
            panic!("root interrupt did not produce a paused invocation")
        };
        assert_eq!(paused.state, QuantumRunState::Paused);
        assert_eq!(
            paused.resume_checkpoint.as_ref(),
            Some(&(
                checkpoint.checkpoint_namespace.clone(),
                checkpoint.checkpoint_id.clone(),
            ))
        );

        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(16).unwrap())
            .await
            .unwrap();
        assert!(events.events.iter().any(|event| {
            event.kind == QuantumEventKind::Observation
                && event.payload["kind"] == "graph_stopped"
                && event.payload["body"]["outcome"] == "interrupted"
        }));
        assert!(
            events
                .events
                .iter()
                .any(|event| event.kind == QuantumEventKind::AttemptPaused)
        );
    }

    #[tokio::test]
    async fn clean_graph_error_still_closes_to_a_quiescent_saver() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, _dispatch) = active_start_saver(&fixture, &run, b"failing-graph").await;
        let invocation = active
            .invoke_compiled(
                std::sync::Arc::new(real_graph(std::sync::Arc::new(FailingChatModel))),
                Input::Value(json!({"messages": [messages::human("fail", None)]})),
                RunOpts::default(),
                |_| {},
            )
            .await;

        assert!(invocation.graph.is_err());
        assert!(
            invocation.saver.is_ok(),
            "a clean flushed graph error retains quiescent saver authority"
        );
    }

    #[tokio::test]
    async fn invocation_seal_rejects_a_stop_marker_with_conflicting_commit_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"stop-authority").await;
        let invocation = active
            .invoke_compiled(
                std::sync::Arc::new(real_graph(std::sync::Arc::new(GenericFakeChatModel::new(
                    [json!("ready")],
                )))),
                Input::Value(json!({"messages": [messages::human("hello", None)]})),
                RunOpts::default(),
                |_| {},
            )
            .await;
        let quiescent = invocation.saver.unwrap();
        let dispatch = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::GraphStopped {
                outcome: DurableGraphOutcome::Completed,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::Recorded(dispatch) => dispatch,
            other => panic!("graph stop was not recorded: {other:?}"),
        };
        allow_observation_commit_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_observation_commits SET request_sha256 = ? \
             WHERE run_id = ? AND event_sequence = 3",
        )
        .bind("ab".repeat(32))
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_observation_commit_immutability(&fixture.store).await;
        let mut seal = super::super::quantum_saver::PendingQuantumInvocationSeal::begin(
            quiescent,
            dispatch,
            3,
            DurableGraphOutcome::Completed,
        )
        .unwrap();

        assert!(matches!(
            fixture
                .store
                .commit_quantum_invocation_seal(&mut seal)
                .await,
            Err(QuantumRunError::CheckpointConflict)
        ));
    }

    #[tokio::test]
    async fn invocation_seal_rejects_a_malformed_graph_stop_body() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"stop-body").await;
        let invocation = active
            .invoke_compiled(
                std::sync::Arc::new(real_graph(std::sync::Arc::new(GenericFakeChatModel::new(
                    [json!("ready")],
                )))),
                Input::Value(json!({"messages": [messages::human("hello", None)]})),
                RunOpts::default(),
                |_| {},
            )
            .await;
        let quiescent = invocation.saver.unwrap();
        let dispatch = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::GraphStopped {
                outcome: DurableGraphOutcome::Completed,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::Recorded(dispatch) => dispatch,
            other => panic!("graph stop was not recorded: {other:?}"),
        };
        let malformed = json!({
            "kind": "graph_stopped",
            "body": {"outcome": "invented", "extra": true}
        });
        let (payload_json, payload_sha256) =
            canonical_json(&malformed, MAX_OBSERVATION_BYTES).unwrap();
        allow_event_mutation(&fixture.store).await;
        allow_observation_commit_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 3",
        )
        .bind(&payload_json)
        .bind(&payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE quantum_observation_commits SET request_sha256 = ? \
             WHERE run_id = ? AND event_sequence = 3",
        )
        .bind(&payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        restore_observation_commit_immutability(&fixture.store).await;
        let mut seal = super::super::quantum_saver::PendingQuantumInvocationSeal::begin(
            quiescent,
            dispatch,
            3,
            DurableGraphOutcome::Completed,
        )
        .unwrap();

        assert!(matches!(
            fixture
                .store
                .commit_quantum_invocation_seal(&mut seal)
                .await,
            Err(QuantumRunError::CheckpointConflict)
        ));
    }

    #[tokio::test]
    async fn cancelled_attestation_commit_retains_exact_resolution_authority() {
        use crate::work_store::{PendingQuantumAttestation, QuantumCheckpointSelection};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancelled-attestation"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let attempt_id = dispatch.attempt_id().clone();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        active
            .saver()
            .put_checkpoint(
                &CheckpointConfig::new(&run.checkpoint_thread_id, "", None),
                Checkpoint {
                    id: "cancelled-attestation".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let mut selection = QuantumCheckpointSelection::new(
            "",
            "cancelled-attestation",
            BTreeMap::from([("".into(), "cancelled-attestation".into())]),
        )
        .unwrap();
        let (entered_sender, commit_entered) = std::sync::mpsc::channel();
        let (release_commit, release_receiver) = std::sync::mpsc::channel();
        selection.block_final_commit_for_test(entered_sender, release_receiver);
        let mut pending = PendingQuantumAttestation::begin(active, dispatch, selection, 2);
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let mut commit = Box::pin(fixture.store.commit_quantum_attestation(&mut pending));

        while commit_entered.try_recv().is_err() {
            assert!(
                poll_once(commit.as_mut()).await.is_pending(),
                "attestation returned before the final SQLite commit barrier"
            );
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let counts: (i64, i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM quantum_run_checkpoints WHERE run_id = ?), \
                        (SELECT COUNT(*) FROM quantum_saver_manifests WHERE run_id = ?), \
                        (SELECT COUNT(*) FROM quantum_saver_manifest_entries WHERE run_id = ?)",
            )
            .bind(run.id.to_string())
            .bind(run.id.to_string())
            .bind(run.id.to_string())
            .fetch_one(&observer.pool)
            .await
            .unwrap();
            if counts == (1, 1, 1) {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;
        assert!(
            pending.abort().is_err(),
            "dispatch must not escape after an ambiguous final commit"
        );

        let foreign = self::fixture().await;
        assert!(
            foreign
                .store
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err(),
            "a foreign WorkStore must not resolve attestation authority"
        );
        fixture.store.pool.close().await;
        assert!(
            fixture
                .store
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err(),
            "a resolver read failure must retain pending authority"
        );

        for statement in [
            "DROP TRIGGER quantum_checkpoints_no_update",
            "DROP TRIGGER quantum_saver_manifest_no_update",
            "DROP TRIGGER quantum_saver_entries_no_update",
            "DROP TRIGGER quantum_saver_entries_no_delete",
            "DROP TRIGGER quantum_saver_checkpoint_no_update",
        ] {
            sqlx::query(statement)
                .execute(&observer.pool)
                .await
                .unwrap();
        }
        let original_receipt_digest: String = sqlx::query_scalar(
            "SELECT metadata_sha256 FROM quantum_run_checkpoints WHERE run_id = ?",
        )
        .bind(run.id.to_string())
        .fetch_one(&observer.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_run_checkpoints SET metadata_sha256 = ? WHERE run_id = ?")
            .bind("aa".repeat(32))
            .bind(run.id.to_string())
            .execute(&observer.pool)
            .await
            .unwrap();
        assert!(
            observer
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        sqlx::query("UPDATE quantum_run_checkpoints SET metadata_sha256 = ? WHERE run_id = ?")
            .bind(original_receipt_digest)
            .bind(run.id.to_string())
            .execute(&observer.pool)
            .await
            .unwrap();

        let original_manifest_digest: String = sqlx::query_scalar(
            "SELECT manifest_sha256 FROM quantum_saver_manifests WHERE run_id = ?",
        )
        .bind(run.id.to_string())
        .fetch_one(&observer.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_saver_manifests SET manifest_sha256 = ? WHERE run_id = ?")
            .bind("bb".repeat(32))
            .bind(run.id.to_string())
            .execute(&observer.pool)
            .await
            .unwrap();
        assert!(
            observer
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        sqlx::query("UPDATE quantum_saver_manifests SET manifest_sha256 = ? WHERE run_id = ?")
            .bind(original_manifest_digest)
            .bind(run.id.to_string())
            .execute(&observer.pool)
            .await
            .unwrap();

        let original_entry_digest: String = sqlx::query_scalar(
            "SELECT checkpoint_sha256 FROM quantum_saver_manifest_entries WHERE run_id = ?",
        )
        .bind(run.id.to_string())
        .fetch_one(&observer.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE quantum_saver_manifest_entries SET checkpoint_sha256 = ? WHERE run_id = ?",
        )
        .bind("cc".repeat(32))
        .bind(run.id.to_string())
        .execute(&observer.pool)
        .await
        .unwrap();
        assert!(
            observer
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        sqlx::query(
            "UPDATE quantum_saver_manifest_entries SET checkpoint_sha256 = ? WHERE run_id = ?",
        )
        .bind(original_entry_digest)
        .bind(run.id.to_string())
        .execute(&observer.pool)
        .await
        .unwrap();

        let original_checkpoint: Vec<u8> = sqlx::query_scalar(
            "SELECT checkpoint FROM checkpoints WHERE thread_id = ? AND checkpoint_id = ?",
        )
        .bind(&run.checkpoint_thread_id)
        .bind("cancelled-attestation")
        .fetch_one(&observer.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE checkpoints SET checkpoint = X'ff' WHERE thread_id = ?")
            .bind(&run.checkpoint_thread_id)
            .execute(&observer.pool)
            .await
            .unwrap();
        assert!(
            observer
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        sqlx::query("UPDATE checkpoints SET checkpoint = ? WHERE thread_id = ?")
            .bind(original_checkpoint)
            .bind(&run.checkpoint_thread_id)
            .execute(&observer.pool)
            .await
            .unwrap();

        sqlx::query(
            "CREATE TABLE attestation_entry_backup AS \
             SELECT * FROM quantum_saver_manifest_entries WHERE run_id = ?",
        )
        .bind(run.id.to_string())
        .execute(&observer.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM quantum_saver_manifest_entries WHERE run_id = ?")
            .bind(run.id.to_string())
            .execute(&observer.pool)
            .await
            .unwrap();
        assert!(
            observer
                .resolve_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        sqlx::query(
            "INSERT INTO quantum_saver_manifest_entries \
             SELECT * FROM attestation_entry_backup",
        )
        .execute(&observer.pool)
        .await
        .unwrap();
        sqlx::query("DROP TABLE attestation_entry_backup")
            .execute(&observer.pool)
            .await
            .unwrap();

        observer
            .resolve_quantum_attestation(&mut pending)
            .await
            .expect("a cancelled acknowledgement lost the attestation resolver");
        let (resolved_dispatch, checkpoint) = pending.finish().unwrap().into_parts();
        assert_eq!(resolved_dispatch.attempt_id(), &attempt_id);
        assert_eq!(checkpoint.receipt().attempt_id, attempt_id);
        assert_eq!(checkpoint.raw_checkpoint_namespace(), "");
        assert!(
            pending.finish().is_err(),
            "attested authority extracts once"
        );
    }

    async fn reopen_accepts(fixture: Fixture) -> bool {
        let home = fixture._home.path().to_path_buf();
        drop(fixture.store);
        WorkStore::open(&home).await.is_ok()
    }

    async fn allow_event_mutation(store: &WorkStore) {
        sqlx::query("DROP TRIGGER quantum_events_no_update")
            .execute(&store.pool)
            .await
            .unwrap();
    }

    async fn paused_with_attested_checkpoint(
        fixture: &Fixture,
    ) -> (QuantumRun, QuantumCheckpointReceipt) {
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(fixture, &run, b"resume-fixture").await;
        let (dispatch, attested) =
            attest_root_checkpoint(fixture, &run, active, dispatch, "resume-fixture", 2).await;
        let receipt = attested.receipt().clone();
        let paused = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Paused(Box::new(receipt.clone())),
        )
        .await
        .unwrap();
        (paused, receipt)
    }

    #[tokio::test]
    async fn old_paused_request_snapshot_never_uses_the_successor_pointer() {
        let fixture = fixture().await;
        let (paused, first) = paused_with_attested_checkpoint(&fixture).await;
        let old_request_id: String = sqlx::query_scalar(
            "SELECT request_id FROM quantum_run_attempts WHERE run_id = ? AND ordinal = 1",
        )
        .bind(paused.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        let claim = verified_resume_claim(&fixture, &paused, &first).await;
        let successor = fixture
            .store
            .quantum_run(&paused.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(successor.state, QuantumRunState::Claimed);
        assert_eq!(successor.latest_attempt_ordinal, 2);

        let replay = fixture
            .store
            .quantum_request_replay_snapshot(
                &paused.id,
                &RunRequestId::from_str(&old_request_id).unwrap(),
                &Sha256Digest::of_bytes(b"resume-fixture"),
                QuantumAttemptOperation::Start,
                None,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replay.attempt.ordinal, 1);
        assert_eq!(replay.attempt.state, QuantumAttemptState::Paused);
        assert_eq!(replay.checkpoint.as_ref(), Some(&first));
        assert_eq!(replay.run, successor);
        assert_ne!(replay.run.latest_attempt_ordinal, replay.attempt.ordinal);
        drop(claim);
    }

    async fn paused_twice_with_attested_checkpoints(
        fixture: &Fixture,
    ) -> (
        QuantumCheckpointReceipt,
        QuantumCheckpointReceipt,
        QuantumRun,
    ) {
        let (paused, first) = paused_with_attested_checkpoint(fixture).await;
        let claim = verified_resume_claim(fixture, &paused, &first).await;
        let mut pending = claim.into_pending_dispatch();
        let (dispatch, active) = fixture
            .store
            .commit_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap();
        active
            .saver()
            .put_checkpoint(
                &CheckpointConfig::new(&paused.checkpoint_thread_id, "", Some("resume-fixture")),
                Checkpoint {
                    id: "resume-fixture-second".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let (dispatch, second) = commit_attestation(
            &fixture.store,
            active,
            dispatch,
            super::super::quantum_saver::QuantumCheckpointSelection::new(
                "",
                "resume-fixture-second",
                BTreeMap::from([("".into(), "resume-fixture-second".into())]),
            )
            .unwrap(),
            5,
        )
        .await
        .unwrap();
        let receipt = second.receipt().clone();
        let paused = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Paused(Box::new(receipt.clone())),
        )
        .await
        .unwrap();
        (first, receipt, paused)
    }

    async fn verified_resume_claim(
        fixture: &Fixture,
        paused: &QuantumRun,
        receipt: &QuantumCheckpointReceipt,
    ) -> Box<super::super::quantum_saver::VerifiedResumeAttemptClaim> {
        use crate::work_store::VerifiedResumeClaimDecision;

        let verified = fixture
            .store
            .prepare_quantum_saver(paused)
            .await
            .unwrap()
            .verify_resume_checkpoint(receipt)
            .await
            .unwrap();
        match fixture
            .store
            .claim_verified_quantum_resume(
                &paused.id,
                paused.revision,
                &RunRequestId::new(),
                verified,
                None,
                &ProcessInstanceId::new(),
                &Sha256Digest::of_bytes(b"resume-dispatch"),
            )
            .await
            .unwrap()
        {
            VerifiedResumeClaimDecision::Claimed(claim) => claim,
            _ => panic!("expected verified resume claim"),
        }
    }

    #[tokio::test]
    async fn resume_dispatch_precommit_failure_returns_claim_authority() {
        use crate::work_store::VerifiedResumeDispatchResolution;

        let fixture = fixture().await;
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;
        let claim = verified_resume_claim(&fixture, &paused, &receipt).await;
        sqlx::query(
            "CREATE TRIGGER reject_resume_dispatch_event \
             BEFORE INSERT ON quantum_run_events \
             WHEN NEW.kind = 'attempt_dispatched' \
             BEGIN SELECT RAISE(ABORT, 'reject resume dispatch'); END",
        )
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        let mut pending = claim.into_pending_dispatch();
        assert!(
            fixture
                .store
                .commit_verified_quantum_resume_dispatch(&mut pending)
                .await
                .is_err()
        );
        sqlx::query("DROP TRIGGER reject_resume_dispatch_event")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        let failed_reader = WorkStore::open(fixture._home.path()).await.unwrap();
        failed_reader.pool.close().await;
        assert!(
            failed_reader
                .resolve_verified_quantum_resume_dispatch(&mut pending)
                .await
                .is_err(),
            "a resolver read failure must not guess durable dispatch state"
        );
        let foreign = self::fixture().await;
        assert!(
            foreign
                .store
                .resolve_verified_quantum_resume_dispatch(&mut pending)
                .await
                .is_err(),
            "a foreign WorkStore must fail closed"
        );
        let VerifiedResumeDispatchResolution::Claimed(recovery) = fixture
            .store
            .resolve_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap()
        else {
            panic!("precommit failure did not restore verified claim authority")
        };
        let restored = fixture
            .store
            .fail_verified_quantum_resume_before_dispatch(recovery, "dispatch rejected")
            .await
            .unwrap();
        assert_eq!(restored.state, QuantumRunState::Paused);
        assert_eq!(restored.resume_checkpoint, paused.resume_checkpoint);
    }

    #[tokio::test]
    async fn resume_dispatch_postcommit_failure_returns_dispatch_authority() {
        use crate::work_store::VerifiedResumeDispatchResolution;

        let fixture = fixture().await;
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;
        let mut claim = verified_resume_claim(&fixture, &paused, &receipt).await;
        claim.fail_activation_after_dispatch_for_test();
        let mut pending = claim.into_pending_dispatch();
        assert!(
            fixture
                .store
                .commit_verified_quantum_resume_dispatch(&mut pending)
                .await
                .is_err()
        );
        let VerifiedResumeDispatchResolution::Dispatched(resolved) = fixture
            .store
            .resolve_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap()
        else {
            panic!("postcommit failure did not return dispatch authority")
        };
        let (dispatch, active) = *resolved;
        active.close_for_attestation().await.unwrap();
        let classified = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::OutcomeUnknown {
                reason: "activation_failed".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(classified.state, QuantumRunState::OutcomeUnknown);
    }

    #[tokio::test]
    async fn cancelled_resume_dispatch_resolves_one_active_saver_after_reopen() {
        use crate::work_store::VerifiedResumeDispatchResolution;

        let fixture = fixture().await;
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;
        let claim = verified_resume_claim(&fixture, &paused, &receipt).await;
        let attempt_id = fixture
            .store
            .quantum_run(&paused.id)
            .await
            .unwrap()
            .unwrap()
            .active_attempt_id
            .unwrap();
        let mut pending = claim.into_pending_dispatch();
        let observer = WorkStore::open(fixture._home.path()).await.unwrap();
        let (commit_entered, release_commit) = block_next_commit(&fixture.store).await;
        let mut commit = Box::pin(
            fixture
                .store
                .commit_verified_quantum_resume_dispatch(&mut pending),
        );

        while commit_entered.try_recv().is_err() {
            assert!(
                poll_once(commit.as_mut()).await.is_pending(),
                "Resume dispatch returned before the SQLite commit barrier"
            );
            tokio::task::yield_now().await;
        }
        release_commit.send(()).unwrap();
        loop {
            let stored = observer.quantum_run(&paused.id).await.unwrap().unwrap();
            if stored.state == QuantumRunState::Running {
                break;
            }
            tokio::task::yield_now().await;
        }
        drop(commit);
        remove_commit_hook(&fixture.store).await;

        let VerifiedResumeDispatchResolution::Dispatched(resolved) = observer
            .resolve_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap()
        else {
            panic!("durable Resume dispatch did not resolve runnable authority")
        };
        let (dispatch, active) = *resolved;
        assert_eq!(dispatch.attempt_id(), &attempt_id);
        assert!(
            observer
                .resolve_verified_quantum_resume_dispatch(&mut pending)
                .await
                .is_err(),
            "resolved Resume authority must be exhausted exactly once"
        );
        active.close_for_attestation().await.unwrap();
        let classified = commit_terminal(
            &observer,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::OutcomeUnknown {
                reason: "test_complete".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(classified.state, QuantumRunState::OutcomeUnknown);
    }

    #[tokio::test]
    async fn prepared_saver_activates_only_after_dispatch_and_scopes_the_official_backend() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"scope"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        let config = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);

        sqlx::query(
            "INSERT INTO checkpoints \
             (thread_id, checkpoint_ns, checkpoint_id, type, checkpoint, metadata) \
             VALUES (?, '', 'orphan', 'msgpack', X'80', X'7b7d')",
        )
        .bind(&run.checkpoint_thread_id)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        assert!(active.saver().get_tuple(&config).await.unwrap().is_none());

        let saved = active
            .saver()
            .put_checkpoint(
                &config,
                Checkpoint {
                    id: "checkpoint-1".into(),
                    ..Default::default()
                },
                &json!({"caller": "metadata"}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        active
            .saver()
            .put_writes_typed(
                &saved,
                &[("channel".into(), Typed::new("json", b"1".to_vec()))],
                "task",
                "path",
            )
            .await
            .unwrap();
        let tuple = active.saver().get_tuple(&config).await.unwrap().unwrap();
        assert_eq!(tuple.checkpoint.id, "checkpoint-1");
        assert_eq!(tuple.pending_writes.len(), 1);
        assert_eq!(tuple.metadata["decepticon"]["run_id"], run.id.to_string());
        assert_eq!(
            tuple.metadata["decepticon"]["attempt_id"],
            dispatch.attempt_id().to_string()
        );
        assert!(
            active
                .saver()
                .get_tuple(&CheckpointConfig::new("another-thread", "", None))
                .await
                .is_err()
        );
        assert!(
            active
                .saver()
                .list_tuples(None, None, None, None)
                .await
                .is_err()
        );
        assert!(
            active
                .saver()
                .delete_thread(&run.checkpoint_thread_id)
                .await
                .is_err()
        );
        active.close_for_attestation().await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_official_saver_hardens_inherited_sidecars_and_reopens() {
        let Fixture {
            _home,
            store,
            authorization,
            graph,
        } = fixture().await;
        let run = store
            .ensure_quantum_run(&authorization, &graph)
            .await
            .unwrap();

        let prepared = store.prepare_quantum_saver(&run).await.unwrap();
        drop(prepared);
        let database = _home.path().join("state/engagements/index.sqlite");
        for suffix in ["-wal", "-shm"] {
            super::super::windows_security::verify_private_path(
                &std::path::PathBuf::from(format!("{}{suffix}", database.display())),
                false,
            )
            .unwrap();
        }

        drop(store);
        let reopened = WorkStore::open(_home.path()).await.unwrap();
        let reopened_run = reopened.quantum_run(&run.id).await.unwrap().unwrap();
        let reopened_saver = reopened.prepare_quantum_saver(&reopened_run).await.unwrap();
        drop(reopened_saver);
    }

    #[tokio::test]
    async fn cancelled_unpolled_saver_mutation_poison_fails_close_without_hanging() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"cancel"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        let config = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);
        let future = active.unpolled_put_for_test(
            config,
            Checkpoint {
                id: "cancelled".into(),
                ..Default::default()
            },
        );
        drop(future);
        let closed = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            active.close_for_attestation(),
        )
        .await;
        assert!(closed.is_ok(), "close barrier must not hang");
        assert!(
            closed.unwrap().is_err(),
            "cancelled mutation must poison attestation"
        );
    }

    #[tokio::test]
    async fn one_dispatch_cannot_activate_two_prepared_savers() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let first = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let second = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"one-saver"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = first.activate(&mut dispatch).await.unwrap();
        assert!(
            second.activate(&mut dispatch).await.is_err(),
            "one durable dispatch must expose only one runnable saver"
        );
        active.close_for_attestation().await.unwrap();
    }

    #[tokio::test]
    async fn committed_or_pending_checkpoint_body_cannot_be_rewritten() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"rewrite"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        let root = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);

        active
            .saver()
            .put_checkpoint(
                &root,
                Checkpoint {
                    id: "committed".into(),
                    ts: "first".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        assert!(
            active
                .saver()
                .put_checkpoint(
                    &root,
                    Checkpoint {
                        id: "committed".into(),
                        ts: "second".into(),
                        ..Default::default()
                    },
                    &json!({}),
                    &IndexMap::new(),
                )
                .await
                .is_err(),
            "a committed checkpoint body must not be replaced"
        );
        let committed = active
            .saver()
            .get_tuple(&CheckpointConfig::new(
                &run.checkpoint_thread_id,
                "",
                Some("committed"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(committed.checkpoint.ts, "first");

        let concurrent_metadata = json!({});
        let concurrent_versions = IndexMap::new();
        let first = active.saver().put_checkpoint(
            &root,
            Checkpoint {
                id: "concurrent".into(),
                ts: "first".into(),
                ..Default::default()
            },
            &concurrent_metadata,
            &concurrent_versions,
        );
        let second = active.saver().put_checkpoint(
            &root,
            Checkpoint {
                id: "concurrent".into(),
                ts: "second".into(),
                ..Default::default()
            },
            &concurrent_metadata,
            &concurrent_versions,
        );
        let (first_result, second_result) = tokio::join!(first, second);
        assert!(
            first_result.is_ok() && second_result.is_err(),
            "a pending checkpoint body must have one writer"
        );
        let concurrent = active
            .saver()
            .get_tuple(&CheckpointConfig::new(
                &run.checkpoint_thread_id,
                "",
                Some("concurrent"),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(concurrent.checkpoint.ts, "first");

        active
            .saver()
            .put_writes_typed(
                &CheckpointConfig::new(&run.checkpoint_thread_id, "", Some("writes-first")),
                &[("pending".into(), Typed::new("json", b"1".to_vec()))],
                "task",
                "",
            )
            .await
            .unwrap();
        active
            .saver()
            .put_checkpoint(
                &root,
                Checkpoint {
                    id: "writes-first".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        active.close_for_attestation().await.unwrap();
    }

    #[tokio::test]
    async fn attestation_rejects_bytes_the_official_saver_cannot_decode() {
        use crate::work_store::QuantumCheckpointSelection;

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"decode"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        active
            .saver()
            .put_checkpoint(
                &CheckpointConfig::new(&run.checkpoint_thread_id, "", None),
                Checkpoint {
                    id: "corrupt".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE checkpoints SET checkpoint = X'ff' \
             WHERE thread_id = ? AND checkpoint_ns = '' AND checkpoint_id = 'corrupt'",
        )
        .bind(&run.checkpoint_thread_id)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        assert!(
            commit_attestation(
                &fixture.store,
                active,
                dispatch,
                QuantumCheckpointSelection::new(
                    "",
                    "corrupt",
                    BTreeMap::from([("".into(), "corrupt".into())]),
                )
                .unwrap(),
                2,
            )
            .await
            .is_err(),
            "opaque hashes must not authorize undecodable saver bytes"
        );
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM quantum_run_checkpoints), \
             (SELECT COUNT(*) FROM quantum_saver_manifests)",
        )
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(counts, (0, 0));
    }

    #[tokio::test]
    async fn attestation_rejects_wrong_saver_type_and_embedded_checkpoint_id() {
        use crate::work_store::QuantumCheckpointSelection;

        for corruption in ["type", "embedded_id"] {
            let fixture = fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
            let claim = claimed(
                fixture
                    .store
                    .claim_quantum_attempt(
                        &run.id,
                        run.revision,
                        &RunRequestId::new(),
                        ClaimOperation::Start,
                        &ProcessInstanceId::new(),
                        &Sha256Digest::of_bytes(corruption.as_bytes()),
                    )
                    .await
                    .unwrap(),
            );
            let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
            let active = prepared.activate(&mut dispatch).await.unwrap();
            let root = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);
            active
                .saver()
                .put_checkpoint(
                    &root,
                    Checkpoint {
                        id: "selected".into(),
                        ..Default::default()
                    },
                    &json!({}),
                    &IndexMap::new(),
                )
                .await
                .unwrap();
            if corruption == "type" {
                sqlx::query(
                    "UPDATE checkpoints SET type = 'json' \
                     WHERE thread_id = ? AND checkpoint_ns = '' \
                       AND checkpoint_id = 'selected'",
                )
                .bind(&run.checkpoint_thread_id)
                .execute(&fixture.store.pool)
                .await
                .unwrap();
            } else {
                active
                    .saver()
                    .put_checkpoint(
                        &root,
                        Checkpoint {
                            id: "other".into(),
                            ..Default::default()
                        },
                        &json!({}),
                        &IndexMap::new(),
                    )
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE checkpoints SET checkpoint = (\
                       SELECT checkpoint FROM checkpoints \
                       WHERE thread_id = ? AND checkpoint_ns = '' \
                         AND checkpoint_id = 'other'\
                     ) WHERE thread_id = ? AND checkpoint_ns = '' \
                       AND checkpoint_id = 'selected'",
                )
                .bind(&run.checkpoint_thread_id)
                .bind(&run.checkpoint_thread_id)
                .execute(&fixture.store.pool)
                .await
                .unwrap();
            }
            assert!(
                commit_attestation(
                    &fixture.store,
                    active,
                    dispatch,
                    QuantumCheckpointSelection::new(
                        "",
                        "selected",
                        BTreeMap::from([("".into(), "selected".into())]),
                    )
                    .unwrap(),
                    2,
                )
                .await
                .is_err(),
                "{corruption} must fail official saver readback"
            );
        }
    }

    #[tokio::test]
    async fn attestation_seals_the_composite_frontier_and_ancestor_closure_atomically() {
        use crate::work_store::QuantumCheckpointSelection;

        const REOPEN_CHILD_HOME: &str = "DECEPTICON_QUANTUM_SAVER_REOPEN_CHILD_HOME";
        const REOPEN_CHILD_RUN: &str = "DECEPTICON_QUANTUM_SAVER_REOPEN_CHILD_RUN";
        const TEST_NAME: &str = "work_store::quantum_run::tests::attestation_seals_the_composite_frontier_and_ancestor_closure_atomically";
        if let (Ok(home), Ok(run_id)) = (
            std::env::var(REOPEN_CHILD_HOME),
            std::env::var(REOPEN_CHILD_RUN),
        ) {
            let reopened = WorkStore::open(std::path::Path::new(&home)).await.unwrap();
            let run_id = run_id.parse::<QuantumRunId>().unwrap();
            let run = reopened.quantum_run(&run_id).await.unwrap().unwrap();
            let (namespace, checkpoint_id) = run.resume_checkpoint.clone().unwrap();
            let mut transaction = reopened.pool.begin().await.unwrap();
            let receipt = load_checkpoint(&mut transaction, &run.id, &namespace, &checkpoint_id)
                .await
                .unwrap();
            transaction.commit().await.unwrap();
            reopened
                .prepare_quantum_saver(&run)
                .await
                .unwrap()
                .verify_resume_checkpoint(&receipt)
                .await
                .unwrap();
            let counts: (i64, i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM quantum_run_checkpoints), \
                 (SELECT COUNT(*) FROM quantum_saver_manifests), \
                 (SELECT COUNT(*) FROM quantum_saver_manifest_entries)",
            )
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
            assert_eq!(counts, (1, 1, 3));
            return;
        }

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"attest"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        let root = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);
        let root_ancestor = active
            .saver()
            .put_checkpoint(
                &root,
                Checkpoint {
                    id: "root-ancestor".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let root_selected = active
            .saver()
            .put_checkpoint(
                &root_ancestor,
                Checkpoint {
                    id: "root-selected".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        active
            .saver()
            .put_writes_typed(
                &root_selected,
                &[("pending".into(), Typed::new("json", b"1".to_vec()))],
                "task",
                "path",
            )
            .await
            .unwrap();
        let nested = CheckpointConfig::new(&run.checkpoint_thread_id, "nested", None);
        active
            .saver()
            .put_checkpoint(
                &nested,
                Checkpoint {
                    id: "nested-selected".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let selection = QuantumCheckpointSelection::new(
            "",
            "root-selected",
            BTreeMap::from([
                ("".to_owned(), "root-selected".to_owned()),
                ("nested".to_owned(), "nested-selected".to_owned()),
            ]),
        )
        .unwrap();
        let (dispatch, attested) =
            commit_attestation(&fixture.store, active, dispatch, selection, 2)
                .await
                .unwrap();
        assert_eq!(attested.receipt().saver_kind, "quantum_sqlite_v1");
        assert!(attested.receipt().checkpoint_namespace.starts_with("qns_"));
        assert_eq!(
            attested.receipt().checkpoint_namespace,
            "qns_bf8e25e1fe102fda1f05672968419eb17254a02f310ee2f120d4c4f8b7ed61a2"
        );
        assert_eq!(attested.raw_checkpoint_namespace(), "");
        let entries: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT role, raw_checkpoint_namespace, raw_checkpoint_id \
             FROM quantum_saver_manifest_entries WHERE run_id = ? \
             ORDER BY ordinal",
        )
        .bind(run.id.to_string())
        .fetch_all(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(
            entries,
            vec![
                ("selected".into(), "".into(), "root-selected".into()),
                ("selected".into(), "nested".into(), "nested-selected".into()),
                ("dependency".into(), "".into(), "root-ancestor".into()),
            ]
        );
        assert!(
            sqlx::query(
                "INSERT OR REPLACE INTO checkpoints \
                 (thread_id, checkpoint_ns, checkpoint_id, type, checkpoint, metadata) \
                 VALUES (?, '', 'root-selected', 'msgpack', X'80', X'7b7d')",
            )
            .bind(&run.checkpoint_thread_id)
            .execute(&fixture.store.pool)
            .await
            .is_err()
        );
        sqlx::query(
            "INSERT INTO writes \
             (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, value) \
             VALUES (?, 'loose', 'loose', 'move-in', '', 0, 'x', 'json', X'31')",
        )
        .bind(&run.checkpoint_thread_id)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "UPDATE writes SET checkpoint_ns = '', checkpoint_id = 'root-selected' \
                 WHERE thread_id = ? AND checkpoint_ns = 'loose' AND checkpoint_id = 'loose'",
            )
            .bind(&run.checkpoint_thread_id)
            .execute(&fixture.store.pool)
            .await
            .is_err(),
            "an UPDATE must not move an unsealed write into a sealed address"
        );
        let paused = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Paused(Box::new(attested.receipt().clone())),
        )
        .await
        .unwrap();
        assert_eq!(paused.state, QuantumRunState::Paused);
        let reopened = WorkStore::open(fixture._home.path()).await.unwrap();
        let manifest_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM quantum_saver_manifests")
                .fetch_one(&reopened.pool)
                .await
                .unwrap();
        assert_eq!(manifest_count, 1);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(TEST_NAME)
            .arg("--nocapture")
            .env(REOPEN_CHILD_HOME, fixture._home.path())
            .env(REOPEN_CHILD_RUN, run.id.to_string())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "separate-process saver reopen failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[tokio::test]
    async fn verified_resume_opens_only_its_dispatch_write_window_and_reseals_dependencies() {
        use crate::work_store::{QuantumCheckpointSelection, VerifiedResumeClaimDecision};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let start = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start-attested"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, start).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        let root = CheckpointConfig::new(&run.checkpoint_thread_id, "", None);
        active
            .saver()
            .put_checkpoint(
                &root,
                Checkpoint {
                    id: "paused-root".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let (dispatch, first) = commit_attestation(
            &fixture.store,
            active,
            dispatch,
            QuantumCheckpointSelection::new(
                "",
                "paused-root",
                BTreeMap::from([("".into(), "paused-root".into())]),
            )
            .unwrap(),
            2,
        )
        .await
        .unwrap();
        let paused = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Paused(Box::new(first.receipt().clone())),
        )
        .await
        .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&paused).await.unwrap();
        let verified = prepared
            .verify_resume_checkpoint(first.receipt())
            .await
            .unwrap();
        let resume = fixture
            .store
            .claim_verified_quantum_resume(
                &paused.id,
                paused.revision,
                &RunRequestId::new(),
                verified,
                None,
                &ProcessInstanceId::new(),
                &Sha256Digest::of_bytes(b"resume"),
            )
            .await
            .unwrap();
        let resume = match resume {
            VerifiedResumeClaimDecision::Claimed(claim) => claim,
            _ => panic!("expected verified resume claim"),
        };
        assert!(
            sqlx::query(
                "INSERT INTO writes \
                 (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, value) \
                 VALUES (?, '', 'paused-root', 'pre-dispatch', '', 0, 'x', 'json', X'31')",
            )
            .bind(&run.checkpoint_thread_id)
            .execute(&fixture.store.pool)
            .await
            .is_err()
        );
        let mut pending = resume.into_pending_dispatch();
        let (resume_dispatch, resume_active) = fixture
            .store
            .commit_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap();
        let selected = CheckpointConfig::new(&run.checkpoint_thread_id, "", Some("paused-root"));
        resume_active
            .saver()
            .put_writes_typed(
                &selected,
                &[("__resume__".into(), Typed::new("json", b"1".to_vec()))],
                "resume-task",
                "",
            )
            .await
            .unwrap();
        resume_active
            .saver()
            .put_checkpoint(
                &selected,
                Checkpoint {
                    id: "resumed-child".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let (resume_dispatch, second) = commit_attestation(
            &fixture.store,
            resume_active,
            resume_dispatch,
            QuantumCheckpointSelection::new(
                "",
                "resumed-child",
                BTreeMap::from([("".into(), "resumed-child".into())]),
            )
            .unwrap(),
            5,
        )
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO writes \
                 (thread_id, checkpoint_ns, checkpoint_id, task_id, task_path, idx, channel, type, value) \
                 VALUES (?, '', 'paused-root', 'post-seal', '', 0, 'x', 'json', X'31')",
            )
            .bind(&run.checkpoint_thread_id)
            .execute(&fixture.store.pool)
            .await
            .is_err()
        );
        let paused_again = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(resume_dispatch),
            TerminalIntent::Paused(Box::new(second.receipt().clone())),
        )
        .await
        .unwrap();
        let prepared = fixture
            .store
            .prepare_quantum_saver(&paused_again)
            .await
            .unwrap();
        let verified = prepared
            .verify_resume_checkpoint(second.receipt())
            .await
            .unwrap();
        let claim = fixture
            .store
            .claim_verified_quantum_resume(
                &paused_again.id,
                paused_again.revision,
                &RunRequestId::new(),
                verified,
                None,
                &ProcessInstanceId::new(),
                &Sha256Digest::of_bytes(b"resume-fail"),
            )
            .await
            .unwrap();
        let claim = match claim {
            VerifiedResumeClaimDecision::Claimed(claim) => claim,
            _ => panic!("expected verified resume claim"),
        };
        let restored = fixture
            .store
            .fail_verified_quantum_resume_before_dispatch(claim, "saver setup failed")
            .await
            .unwrap();
        assert_eq!(restored.state, QuantumRunState::Paused);
        assert_eq!(
            restored.resume_checkpoint,
            Some((
                second.receipt().checkpoint_namespace.clone(),
                second.receipt().checkpoint_id.clone(),
            ))
        );
        sqlx::query("DROP TRIGGER quantum_saver_checkpoint_no_update")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE checkpoints SET checkpoint = X'80' \
             WHERE thread_id = ? AND checkpoint_ns = '' AND checkpoint_id = 'resumed-child'",
        )
        .bind(&run.checkpoint_thread_id)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        let prepared = fixture
            .store
            .prepare_quantum_saver(&restored)
            .await
            .unwrap();
        assert!(
            prepared
                .verify_resume_checkpoint(second.receipt())
                .await
                .is_err(),
            "changed raw bytes must invalidate the typed resume proof"
        );
    }

    #[tokio::test]
    async fn v8_reserved_saver_kind_remains_readable_history_only() {
        let fixture = fixture().await;
        let home = fixture._home.path().to_path_buf();
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;

        for statement in [
            "DROP TABLE quantum_observation_commits",
            "DROP TABLE quantum_saver_manifest_entries",
            "DROP TABLE quantum_saver_manifests",
            "DROP TABLE writes",
            "DROP TABLE checkpoints",
        ] {
            sqlx::query(statement)
                .execute(&fixture.store.pool)
                .await
                .unwrap();
        }
        sqlx::query("PRAGMA user_version = 8")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        fixture.store.pool.close().await;

        let reopened = WorkStore::open(&home).await.unwrap();
        let restored = reopened.quantum_run(&paused.id).await.unwrap().unwrap();
        assert_eq!(restored, paused);
        let mut transaction = reopened.pool.begin().await.unwrap();
        let preserved = load_checkpoint(
            &mut transaction,
            &paused.id,
            &receipt.checkpoint_namespace,
            &receipt.checkpoint_id,
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();
        assert_eq!(preserved, receipt);
        assert!(
            reopened
                .prepare_quantum_saver(&restored)
                .await
                .unwrap()
                .verify_resume_checkpoint(&preserved)
                .await
                .is_err(),
            "history without a v9 manifest must not become executable"
        );
    }

    #[tokio::test]
    async fn precommit_failure_retains_pending_and_reopen_inserts_exact_attestation_once() {
        use crate::work_store::{PendingQuantumAttestation, QuantumCheckpointSelection};

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let prepared = fixture.store.prepare_quantum_saver(&run).await.unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"crash-window"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let active = prepared.activate(&mut dispatch).await.unwrap();
        active
            .saver()
            .put_checkpoint(
                &CheckpointConfig::new(&run.checkpoint_thread_id, "", None),
                Checkpoint {
                    id: "orphan-after-crash".into(),
                    ..Default::default()
                },
                &json!({}),
                &IndexMap::new(),
            )
            .await
            .unwrap();
        let mut selection = QuantumCheckpointSelection::new(
            "",
            "orphan-after-crash",
            BTreeMap::from([("".into(), "orphan-after-crash".into())]),
        )
        .unwrap();
        selection.fail_after_receipt_insert_for_test();
        let mut pending = PendingQuantumAttestation::begin(active, dispatch, selection, 2);
        assert!(
            fixture
                .store
                .commit_quantum_attestation(&mut pending)
                .await
                .is_err()
        );
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM checkpoints), \
             (SELECT COUNT(*) FROM quantum_run_checkpoints), \
             (SELECT COUNT(*) FROM quantum_saver_manifests)",
        )
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(counts, (1, 0, 0));

        let reopened = WorkStore::open(fixture._home.path()).await.unwrap();
        reopened
            .resolve_quantum_attestation(&mut pending)
            .await
            .unwrap();
        let (dispatch, attested) = pending.finish().unwrap().into_parts();
        assert_eq!(dispatch.attempt_id(), &attested.receipt().attempt_id);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT (SELECT COUNT(*) FROM quantum_run_checkpoints) + \
                        (SELECT COUNT(*) FROM quantum_saver_manifests) + \
                        (SELECT COUNT(*) FROM quantum_saver_manifest_entries)"
            )
            .fetch_one(&reopened.pool)
            .await
            .unwrap(),
            3
        );
    }

    async fn restore_event_immutability(store: &WorkStore) {
        sqlx::query(
            "CREATE TRIGGER quantum_events_no_update BEFORE UPDATE ON quantum_run_events \
             BEGIN SELECT RAISE(ABORT, 'quantum events are append-only'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();
    }

    async fn allow_attempt_mutation(store: &WorkStore) {
        sqlx::query("DROP TRIGGER quantum_attempts_immutable_identity")
            .execute(&store.pool)
            .await
            .unwrap();
    }

    async fn restore_attempt_immutability(store: &WorkStore) {
        sqlx::query(
            "CREATE TRIGGER quantum_attempts_immutable_identity BEFORE UPDATE OF \
             id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             claim_token_sha256, resume_checkpoint_namespace, resume_checkpoint_id, \
             resume_value_sha256, claimed_at ON quantum_run_attempts \
             BEGIN SELECT RAISE(ABORT, 'quantum attempt identity is immutable'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();
    }

    async fn corrupt_resume_value(store: &WorkStore, attempt_id: &QuantumAttemptId, digest: &str) {
        let mut connection = store.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER quantum_attempts_immutable_identity")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("UPDATE quantum_run_attempts SET resume_value_sha256 = ? WHERE id = ?")
            .bind(digest)
            .bind(attempt_id.to_string())
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER quantum_attempts_immutable_identity BEFORE UPDATE OF \
             id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
             claim_token_sha256, resume_checkpoint_namespace, resume_checkpoint_id, \
             resume_value_sha256, claimed_at ON quantum_run_attempts \
             BEGIN SELECT RAISE(ABORT, 'quantum attempt identity is immutable'); END",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn exact_run_is_lazy_stable_and_rejects_a_different_graph_pin() {
        let fixture = fixture().await;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quantum_runs")
            .fetch_one(&fixture.store.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        let first = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let replay = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        assert_eq!(replay, first);
        let unsupported =
            RunGraphPin::new("work_v1", Sha256Digest::of_bytes(b"old-graph")).unwrap();
        assert!(matches!(
            fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &unsupported)
                .await,
            Err(QuantumRunError::GraphConflict)
        ));
        assert_eq!(
            fixture.store.quantum_run(&first.id).await.unwrap(),
            Some(first)
        );
    }

    #[tokio::test]
    async fn separate_store_handles_issue_only_one_concurrent_claim() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let other = WorkStore::open(fixture._home.path()).await.unwrap();
        let left_request = RunRequestId::new();
        let right_request = RunRequestId::new();
        let process = ProcessInstanceId::new();
        let input = Sha256Digest::of_bytes(b"input");
        let (left, right) = tokio::join!(
            fixture.store.claim_quantum_attempt(
                &run.id,
                run.revision,
                &left_request,
                ClaimOperation::Start,
                &process,
                &input,
            ),
            other.claim_quantum_attempt(
                &run.id,
                run.revision,
                &right_request,
                ClaimOperation::Start,
                &process,
                &input,
            )
        );
        assert_eq!(
            [left.is_ok(), right.is_ok()]
                .into_iter()
                .filter(|value| *value)
                .count(),
            1
        );
        let loser = if left.is_err() { left } else { right };
        assert!(matches!(
            loser,
            Err(QuantumRunError::StaleRevision | QuantumRunError::ActiveAttempt)
        ));
    }

    #[tokio::test]
    async fn request_replay_has_no_capability_and_stale_claim_cannot_dispatch_twice() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let request = RunRequestId::new();
        let process = ProcessInstanceId::new();
        let input = Sha256Digest::of_bytes(b"exact request bytes");
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &request,
                    ClaimOperation::Start,
                    &process,
                    &input,
                )
                .await
                .unwrap(),
        );
        let replay = fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &request,
                ClaimOperation::Start,
                &process,
                &input,
            )
            .await
            .unwrap();
        assert!(matches!(replay, ClaimDecision::Replay(_)));
        assert!(matches!(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &request,
                    ClaimOperation::Start,
                    &process,
                    &Sha256Digest::of_bytes(b"changed"),
                )
                .await,
            Err(QuantumRunError::RequestConflict)
        ));
        let mut pending = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending)
            .await
            .unwrap();
        assert!(matches!(
            fixture.store.commit_quantum_dispatch(&mut pending).await,
            Err(QuantumRunError::StaleCapability)
        ));
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, NonZeroU16::new(10).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events
                .events
                .iter()
                .map(|event| event.kind)
                .collect::<Vec<_>>(),
            [
                QuantumEventKind::AttemptClaimed,
                QuantumEventKind::AttemptDispatched,
            ]
        );
        let completed = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Completed,
        )
        .await
        .unwrap();
        assert_eq!(completed.state, QuantumRunState::Completed);
    }

    #[tokio::test]
    async fn event_pages_ignore_unrelated_corrupt_run_history() {
        let fixture = fixture().await;
        let requested = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let unrelated_run = QuantumRunId::new();
        let unrelated_attempt = QuantumAttemptId::new();
        let now = Utc::now().to_rfc3339();
        let (_, empty_payload_sha256) = canonical_json(&json!({}), MAX_OBSERVATION_BYTES).unwrap();
        let mut connection = fixture.store.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO quantum_runs \
             (id, work_id, intent_id, binding_digest, runtime_generation, checkpoint_thread_id, \
              graph_id, graph_revision_sha256, state, active_attempt_id, latest_attempt_ordinal, \
              next_event_sequence, resume_checkpoint_namespace, resume_checkpoint_id, revision, \
              created_at, updated_at) \
             VALUES (?, ?, 'unrelated-intent', ?, 'unrelated-generation', ?, 'work_v1', ?, \
              'running', ?, 1, 2, NULL, NULL, 1, ?, ?)",
        )
        .bind(unrelated_run.to_string())
        .bind(fixture.authorization.intent.work_id.as_str())
        .bind("66".repeat(32))
        .bind(Uuid::new_v4().to_string())
        .bind("77".repeat(32))
        .bind(unrelated_attempt.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO quantum_run_attempts \
             (id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
              claim_token_sha256, resume_checkpoint_namespace, resume_checkpoint_id, \
              resume_value_sha256, state, claimed_at, dispatched_at, finished_at) \
             VALUES (?, ?, 1, 'start', ?, ?, ?, ?, NULL, NULL, NULL, 'dispatched', ?, ?, NULL)",
        )
        .bind(unrelated_attempt.to_string())
        .bind(unrelated_run.to_string())
        .bind(RunRequestId::new().to_string())
        .bind("88".repeat(32))
        .bind(ProcessInstanceId::new().to_string())
        .bind("99".repeat(32))
        .bind(&now)
        .bind(&now)
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             VALUES (?, 1, ?, 'attempt_claimed', '{}', ?, ?)",
        )
        .bind(unrelated_run.to_string())
        .bind(unrelated_attempt.to_string())
        .bind(empty_payload_sha256)
        .bind(&now)
        .execute(&mut *connection)
        .await
        .unwrap();
        drop(connection);

        let page = fixture
            .store
            .quantum_run_events(&requested.id, 0, NonZeroU16::new(1).unwrap())
            .await
            .unwrap();
        assert!(page.events.is_empty());
    }

    #[tokio::test]
    async fn recovery_separates_safe_retry_from_ambiguous_post_dispatch_outcome() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let first_process = ProcessInstanceId::new();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &first_process,
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let mut pending = claim.into_pending_dispatch();
        let report = fixture
            .store
            .classify_abandoned_quantum_attempts(&ProcessInstanceId::new())
            .await
            .unwrap();
        assert_eq!(report.failed_before_dispatch, 1);
        let retryable = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(retryable.state, QuantumRunState::Retryable);
        let QuantumDispatchResolution::Closed(resolved) = fixture
            .store
            .resolve_quantum_dispatch(&mut pending)
            .await
            .unwrap()
        else {
            panic!("classified pre-dispatch attempt did not resolve closed")
        };
        assert_eq!(*resolved, retryable);
        let retry = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    retryable.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &first_process,
                    &Sha256Digest::of_bytes(b"retry"),
                )
                .await
                .unwrap(),
        );
        commit_dispatch(&fixture.store, retry).await.unwrap();
        let report = fixture
            .store
            .classify_abandoned_quantum_attempts(&ProcessInstanceId::new())
            .await
            .unwrap();
        assert_eq!(report.outcome_unknown, 1);
        let unknown = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(unknown.state, QuantumRunState::OutcomeUnknown);
        assert!(matches!(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    unknown.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &first_process,
                    &Sha256Digest::of_bytes(b"illegal"),
                )
                .await,
            Err(QuantumRunError::InvalidOperation)
        ));
        assert_eq!(
            fixture
                .store
                .classify_abandoned_quantum_attempts(&ProcessInstanceId::new())
                .await
                .unwrap(),
            RecoveryReport::default()
        );
    }

    #[tokio::test]
    async fn pause_resume_and_cancellation_require_their_typed_capabilities() {
        use crate::work_store::VerifiedResumeClaimDecision;

        let fixture = fixture().await;
        let process = ProcessInstanceId::new();
        let (paused, receipt) = paused_with_attested_checkpoint(&fixture).await;
        let verified = fixture
            .store
            .prepare_quantum_saver(&paused)
            .await
            .unwrap()
            .verify_resume_checkpoint(&receipt)
            .await
            .unwrap();
        assert_eq!(paused.state, QuantumRunState::Paused);
        assert_eq!(
            paused.resume_checkpoint,
            Some((
                receipt.checkpoint_namespace.clone(),
                receipt.checkpoint_id.clone()
            ))
        );
        assert!(matches!(
            fixture
                .store
                .claim_quantum_attempt(
                    &paused.id,
                    paused.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &process,
                    &Sha256Digest::of_bytes(b"retry"),
                )
                .await,
            Err(QuantumRunError::InvalidOperation)
        ));
        let resume_value = Sha256Digest::of_bytes(b"resume-value");
        let resume = fixture
            .store
            .claim_verified_quantum_resume(
                &paused.id,
                paused.revision,
                &RunRequestId::new(),
                verified,
                Some(&resume_value),
                &process,
                &Sha256Digest::of_bytes(b"resume"),
            )
            .await
            .unwrap();
        let VerifiedResumeClaimDecision::Claimed(resume) = resume else {
            panic!("expected verified resume claim")
        };
        let claimed_run = fixture
            .store
            .quantum_run(&paused.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed_run.state, QuantumRunState::Claimed);
        assert_eq!(claimed_run.resume_checkpoint, None);
        let mut pending = resume.into_pending_dispatch();
        let (resumed, active) = fixture
            .store
            .commit_verified_quantum_resume_dispatch(&mut pending)
            .await
            .unwrap();
        active.close_for_attestation().await.unwrap();
        let mut pending_cancel = resumed.prepare_cancel(CancelReason::Operator).unwrap();
        fixture
            .store
            .commit_quantum_cancel(&mut pending_cancel)
            .await
            .unwrap();
        let CancelCommitResolution::Requested(cancel) = pending_cancel.finish().unwrap() else {
            panic!("cancel request was not committed")
        };
        let cancelled = commit_terminal(
            &fixture.store,
            TerminalAuthority::Cancelling(cancel),
            TerminalIntent::Cancelled,
        )
        .await
        .unwrap();
        assert_eq!(cancelled.state, QuantumRunState::Cancelled);
        assert_eq!(cancelled.resume_checkpoint, None);
    }

    #[tokio::test]
    async fn a_failed_event_insert_rolls_back_the_state_transition() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        sqlx::query(
            "CREATE TRIGGER reject_quantum_event BEFORE INSERT ON quantum_run_events \
             BEGIN SELECT RAISE(ABORT, 'test event failure'); END",
        )
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        let mut pending = claim.into_pending_dispatch();
        assert!(
            fixture
                .store
                .commit_quantum_dispatch(&mut pending)
                .await
                .is_err()
        );
        sqlx::query("DROP TRIGGER reject_quantum_event")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        let unchanged = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        assert_eq!(unchanged.state, QuantumRunState::Claimed);
        let state: String = sqlx::query_scalar(
            "SELECT state FROM quantum_run_attempts WHERE id = ? AND run_id = ?",
        )
        .bind(pending.claim().unwrap().attempt_id.to_string())
        .bind(run.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(state, "claimed");
        let QuantumDispatchResolution::Claimed(claim) = fixture
            .store
            .resolve_quantum_dispatch(&mut pending)
            .await
            .unwrap()
        else {
            panic!("rolled-back dispatch did not restore claim authority")
        };
        commit_dispatch(&fixture.store, claim).await.unwrap();
    }

    #[tokio::test]
    async fn durable_assistant_observations_have_stable_canonical_bytes() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let dispatch = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::AssistantText {
                text: "same".into(),
                truncated: false,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::Recorded(dispatch) => dispatch,
            ObservationCommitResolution::CancelRequested(_) => {
                panic!("event budget was not exhausted")
            }
            ObservationCommitResolution::Absent(_) => panic!("commit was absent"),
        };
        commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::AssistantText {
                text: "same".into(),
                truncated: false,
            },
        )
        .await
        .unwrap();
        let stored_events: Vec<(String, String)> = sqlx::query_as(
            "SELECT payload_json, payload_sha256 FROM quantum_run_events \
             WHERE run_id = ? AND sequence IN (3, 4) ORDER BY sequence",
        )
        .bind(run.id.to_string())
        .fetch_all(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(stored_events.len(), 2);
        assert_eq!(stored_events[0], stored_events[1]);
        assert_eq!(
            stored_events[0].0,
            r#"{"body":{"text":"same","truncated":false},"kind":"assistant_text"}"#
        );
        assert_eq!(
            stored_events[0].1,
            hex_sha256(stored_events[0].0.as_bytes())
        );
    }

    #[tokio::test]
    async fn observation_commit_survives_reopen_with_dense_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"observation-commit"),
                )
                .await
                .unwrap(),
        );
        let attempt_id = claim.attempt_id.clone();
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let observation = DurableQuantumObservation::AssistantText {
            text: "durable".into(),
            truncated: false,
        };
        let (payload_json, payload_sha256) = canonical_json(
            &durable_observation_payload(observation.clone()).unwrap(),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        commit_observation(&fixture.store, dispatch, observation)
            .await
            .unwrap();

        let home = fixture._home.path().to_path_buf();
        drop(fixture.store);
        let reopened = WorkStore::open(&home).await.unwrap();
        let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
            "SELECT ordinal, request_sha256, event_sequence, decision \
             FROM quantum_observation_commits WHERE run_id = ? AND attempt_id = ? \
             ORDER BY ordinal",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .fetch_all(&reopened.pool)
        .await
        .unwrap();

        assert_eq!(
            payload_json,
            r#"{"body":{"text":"durable","truncated":false},"kind":"assistant_text"}"#
        );
        assert_eq!(rows, vec![(1, payload_sha256, 3, "recorded".into())]);
    }

    #[tokio::test]
    async fn precommit_observation_resolution_returns_absent_authority() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"absent-observation"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let mut pending = dispatch
            .prepare_observation(DurableQuantumObservation::Interrupted {
                count: 1,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            })
            .unwrap();

        fixture
            .store
            .resolve_quantum_observation(&mut pending)
            .await
            .unwrap();
        assert!(matches!(
            pending.finish().unwrap(),
            ObservationCommitResolution::Absent(_)
        ));
    }

    #[tokio::test]
    async fn same_observation_ordinal_with_different_bytes_is_a_conflict() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"conflicting-observation"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let attempt_id = dispatch.attempt_id.clone();
        let mut pending = dispatch
            .prepare_observation(DurableQuantumObservation::AssistantText {
                text: "pending bytes".into(),
                truncated: false,
            })
            .unwrap();
        let payload = durable_observation_payload(DurableQuantumObservation::AssistantText {
            text: "different committed bytes".into(),
            truncated: false,
        })
        .unwrap();
        let (payload_json, payload_sha256) =
            canonical_json(&payload, MAX_OBSERVATION_BYTES).unwrap();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             VALUES (?, 3, ?, 'observation', ?, ?, ?)",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(payload_json)
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO quantum_observation_commits \
             (run_id, attempt_id, ordinal, request_sha256, event_sequence, decision, committed_at) \
             VALUES (?, ?, 1, ?, 3, 'recorded', ?)",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE quantum_runs SET next_event_sequence = 4, revision = revision + 1, \
             updated_at = ? WHERE id = ?",
        )
        .bind(now)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();

        assert!(matches!(
            fixture
                .store
                .resolve_quantum_observation(&mut pending)
                .await,
            Err(QuantumRunError::RequestConflict)
        ));
    }

    #[tokio::test]
    async fn paused_run_without_resume_event_capacity_closes_durably() {
        use crate::work_store::VerifiedResumeClaimDecision;

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let (active, dispatch) = active_start_saver(&fixture, &run, b"start").await;
        let payload = json!({"kind": "fill", "body": null});
        let (payload_json, payload_sha256) =
            canonical_json(&payload, MAX_OBSERVATION_BYTES).unwrap();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "WITH RECURSIVE sequence(value) AS (SELECT 3 UNION ALL SELECT value + 1 \
             FROM sequence WHERE value < 4093) \
             INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             SELECT ?, value, ?, 'observation', ?, ?, ? FROM sequence",
        )
        .bind(run.id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .bind(&payload_json)
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_runs SET next_event_sequence = 4094 WHERE id = ?")
            .bind(run.id.to_string())
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        let (dispatch, attested) = attest_root_checkpoint(
            &fixture,
            &run,
            active,
            dispatch,
            "capacity-checkpoint",
            4093,
        )
        .await;
        let receipt = attested.receipt().clone();
        let paused = commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Paused(Box::new(receipt.clone())),
        )
        .await
        .unwrap();
        assert_eq!(paused.next_event_sequence, 4095);
        let verified = fixture
            .store
            .prepare_quantum_saver(&paused)
            .await
            .unwrap()
            .verify_resume_checkpoint(&receipt)
            .await
            .unwrap();
        let closed = fixture
            .store
            .claim_verified_quantum_resume(
                &paused.id,
                paused.revision,
                &RunRequestId::new(),
                verified,
                None,
                &ProcessInstanceId::new(),
                &Sha256Digest::of_bytes(b"resume"),
            )
            .await
            .unwrap();
        let VerifiedResumeClaimDecision::Closed(closed) = closed else {
            panic!("insufficient capacity did not close the run");
        };
        assert_eq!(closed.state, QuantumRunState::OutcomeUnknown);
        assert_eq!(closed.resume_checkpoint, None);
        assert_eq!(closed.next_event_sequence, 4096);
    }

    #[tokio::test]
    async fn event_budget_uses_two_reserved_slots_for_cancel_and_final_outcome() {
        use crate::quantum_invocation::signal_durable_cancel;

        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let payload = json!({"kind": "fill", "body": null});
        let (payload_json, payload_sha256) =
            canonical_json(&payload, MAX_OBSERVATION_BYTES).unwrap();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "WITH RECURSIVE sequence(value) AS (SELECT 3 UNION ALL SELECT value + 1 \
             FROM sequence WHERE value < 4094) \
             INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             SELECT ?, value, ?, 'observation', ?, ?, ? FROM sequence",
        )
        .bind(run.id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .bind(&payload_json)
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "WITH RECURSIVE sequence(value) AS (SELECT 3 UNION ALL SELECT value + 1 \
             FROM sequence WHERE value < 4094) \
             INSERT INTO quantum_observation_commits \
             (run_id, attempt_id, ordinal, request_sha256, event_sequence, decision, committed_at) \
             SELECT ?, ?, value - 2, ?, value, 'recorded', ? FROM sequence",
        )
        .bind(run.id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_runs SET next_event_sequence = 4095 WHERE id = ?")
            .bind(run.id.to_string())
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        dispatch.last_event_sequence = 4094;
        dispatch.next_observation_ordinal = NonZeroU32::new(4093).unwrap();
        let cancel = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::AssistantText {
                text: "overflow".into(),
                truncated: false,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::CancelRequested(cancel) => cancel,
            ObservationCommitResolution::Recorded(_) => panic!("reserved event slot was not used"),
            ObservationCommitResolution::Absent(_) => panic!("commit was absent"),
        };
        let control = quantum_agent_harness::quantum_agent::runtime::RunControl::default();
        let mut durable_reason = None;
        signal_durable_cancel(
            &control,
            &mut durable_reason,
            CancelReason::EventBudgetExhausted,
        );
        signal_durable_cancel(&control, &mut durable_reason, CancelReason::Operator);
        assert_eq!(durable_reason, Some(CancelReason::EventBudgetExhausted));
        assert_eq!(
            control.cancel_reason().as_deref(),
            Some("event_budget_exhausted")
        );
        let finished = commit_terminal(
            &fixture.store,
            TerminalAuthority::Cancelling(cancel),
            TerminalIntent::OutcomeUnknown {
                reason: "cancellation acknowledgement unavailable".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(finished.next_event_sequence, 4097);
        let tail: Vec<(i64, String)> = sqlx::query_as(
            "SELECT sequence, kind FROM quantum_run_events WHERE run_id = ? \
             AND sequence >= 4095 ORDER BY sequence",
        )
        .bind(run.id.to_string())
        .fetch_all(&fixture.store.pool)
        .await
        .unwrap();
        assert_eq!(
            tail,
            [
                (4095, "event_budget_exhausted".into()),
                (4096, "outcome_unknown".into())
            ]
        );
    }

    #[tokio::test]
    async fn v9_observation_and_budget_history_backfills_without_rewriting_events() {
        let fixture = fixture().await;
        let home = fixture._home.path().to_path_buf();
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"v9-backfill"),
                )
                .await
                .unwrap(),
        );
        let mut dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let attempt_id = dispatch.attempt_id.clone();
        let payload = json!({"kind": "legacy", "body": {"nested": {"b": 2, "a": 1}}});
        let (payload_json, payload_sha256) =
            canonical_json(&payload, MAX_OBSERVATION_BYTES).unwrap();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "WITH RECURSIVE sequence(value) AS (SELECT 3 UNION ALL SELECT value + 1 \
             FROM sequence WHERE value < 4094) \
             INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             SELECT ?, value, ?, 'observation', ?, ?, ? FROM sequence",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(&payload_json)
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "WITH RECURSIVE sequence(value) AS (SELECT 3 UNION ALL SELECT value + 1 \
             FROM sequence WHERE value < 4094) \
             INSERT INTO quantum_observation_commits \
             (run_id, attempt_id, ordinal, request_sha256, event_sequence, decision, committed_at) \
             SELECT ?, ?, value - 2, ?, value, 'recorded', ? FROM sequence",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(&payload_sha256)
        .bind(&now)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_runs SET next_event_sequence = 4095 WHERE id = ?")
            .bind(run.id.to_string())
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        dispatch.last_event_sequence = 4094;
        dispatch.next_observation_ordinal = NonZeroU32::new(4093).unwrap();
        let cancel = match commit_observation(
            &fixture.store,
            dispatch,
            DurableQuantumObservation::Interrupted {
                count: 1,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            },
        )
        .await
        .unwrap()
        {
            ObservationCommitResolution::CancelRequested(cancel) => cancel,
            other => panic!("expected budget cancellation, got {other:?}"),
        };
        commit_terminal(
            &fixture.store,
            TerminalAuthority::Cancelling(cancel),
            TerminalIntent::OutcomeUnknown {
                reason: "legacy cancellation acknowledgement unavailable".into(),
            },
        )
        .await
        .unwrap();
        let before: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT sequence, kind, payload_sha256, created_at FROM quantum_run_events \
             WHERE run_id = ? ORDER BY sequence",
        )
        .bind(run.id.to_string())
        .fetch_all(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query("DROP TABLE quantum_observation_commits")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 9")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        fixture.store.pool.close().await;

        let reopened = WorkStore::open(&home).await.unwrap();
        let after: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT sequence, kind, payload_sha256, created_at FROM quantum_run_events \
             WHERE run_id = ? ORDER BY sequence",
        )
        .bind(run.id.to_string())
        .fetch_all(&reopened.pool)
        .await
        .unwrap();
        assert_eq!(after, before);
        let commits: Vec<(i64, Option<String>, i64, String)> = sqlx::query_as(
            "SELECT ordinal, request_sha256, event_sequence, decision \
             FROM quantum_observation_commits WHERE run_id = ? ORDER BY ordinal",
        )
        .bind(run.id.to_string())
        .fetch_all(&reopened.pool)
        .await
        .unwrap();
        assert_eq!(commits.len(), 4093);
        assert_eq!(
            commits.first(),
            Some(&(1, Some(payload_sha256), 3, "recorded".into()))
        );
        assert_eq!(
            commits.last(),
            Some(&(4093, None, 4095, "legacy_cancel_requested".into()))
        );
    }

    #[tokio::test]
    async fn reopen_rejects_an_observation_commit_ordinal_gap() {
        let (fixture, run, _) = fixture_with_recorded_observation().await;
        allow_observation_commit_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_observation_commits SET ordinal = 2 WHERE run_id = ? AND ordinal = 1",
        )
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_observation_commit_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_an_observation_commit_with_the_wrong_digest() {
        let (fixture, run, _) = fixture_with_recorded_observation().await;
        allow_observation_commit_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_observation_commits SET request_sha256 = ? \
             WHERE run_id = ? AND ordinal = 1",
        )
        .bind("ab".repeat(32))
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_observation_commit_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_an_observation_commit_with_an_orphan_event() {
        let (fixture, run, _) = fixture_with_recorded_observation().await;
        allow_observation_commit_mutation(&fixture.store).await;
        let mut connection = fixture.store.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE quantum_observation_commits SET event_sequence = 4 \
             WHERE run_id = ? AND ordinal = 1",
        )
        .bind(run.id.to_string())
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        restore_observation_commit_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_an_observation_commit_for_the_wrong_event_kind() {
        let (fixture, run, _) = fixture_with_recorded_observation().await;
        allow_event_mutation(&fixture.store).await;
        let (payload_json, payload_sha256) =
            canonical_json(&json!({"reason": "operator"}), MAX_OBSERVATION_BYTES).unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET kind = 'cancel_requested', payload_json = ?, \
             payload_sha256 = ? WHERE run_id = ? AND sequence = 3",
        )
        .bind(payload_json)
        .bind(payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_an_observation_commit_owned_by_the_wrong_attempt() {
        let (fixture, run, dispatch) = fixture_with_recorded_observation().await;
        let second_id = QuantumAttemptId::new();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO quantum_run_attempts \
             (id, run_id, ordinal, operation, request_id, request_sha256, owner_process_id, \
              claim_token_sha256, resume_checkpoint_namespace, resume_checkpoint_id, \
              resume_value_sha256, state, claimed_at, dispatched_at, finished_at) \
             SELECT ?, run_id, 2, 'retry', ?, request_sha256, owner_process_id, \
              claim_token_sha256, NULL, NULL, NULL, 'failed_before_dispatch', ?, NULL, ? \
             FROM quantum_run_attempts WHERE run_id = ? AND id = ?",
        )
        .bind(second_id.to_string())
        .bind(RunRequestId::new().to_string())
        .bind(&now)
        .bind(&now)
        .bind(run.id.to_string())
        .bind(dispatch.attempt_id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        allow_observation_commit_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_observation_commits SET attempt_id = ? \
             WHERE run_id = ? AND ordinal = 1",
        )
        .bind(second_id.to_string())
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_observation_commit_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_a_rehashed_event_that_contradicts_attempt_state() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Completed,
        )
        .await
        .unwrap();
        sqlx::query("DROP TRIGGER quantum_events_no_update")
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        let (payload_json, payload_sha256) = canonical_json(
            &json!({"kind": "forged", "body": null}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET kind = 'observation', payload_json = ?, \
             payload_sha256 = ? WHERE run_id = ? AND sequence = 3",
        )
        .bind(payload_json)
        .bind(payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER quantum_events_no_update BEFORE UPDATE ON quantum_run_events \
             BEGIN SELECT RAISE(ABORT, 'quantum events are append-only'); END",
        )
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        let home = fixture._home.path().to_path_buf();
        drop(fixture.store);
        assert!(matches!(
            WorkStore::open(&home).await,
            Err(WorkStoreError::InvalidStoredState(_))
        ));
    }

    #[tokio::test]
    async fn reopen_rejects_claim_payload_that_mismatches_the_attempt() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        allow_event_mutation(&fixture.store).await;
        let (payload_json, payload_sha256) = canonical_json(
            &json!({"operation": "retry", "ordinal": 1}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 1",
        )
        .bind(payload_json)
        .bind(payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_duplicate_dispatch_without_a_claim_prefix() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        commit_dispatch(&fixture.store, claim).await.unwrap();
        allow_event_mutation(&fixture.store).await;
        let (payload_json, payload_sha256) =
            canonical_json(&json!({}), MAX_OBSERVATION_BYTES).unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET kind = 'attempt_dispatched', payload_json = ?, \
             payload_sha256 = ? WHERE run_id = ? AND sequence = 1",
        )
        .bind(payload_json)
        .bind(payload_sha256)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_interleaved_attempt_event_ranges() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let first = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let retryable = fixture
            .store
            .fail_quantum_before_dispatch(&first, "retry")
            .await
            .unwrap();
        let second = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    retryable.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"retry"),
                )
                .await
                .unwrap(),
        );
        fixture
            .store
            .fail_quantum_before_dispatch(&second, "retry again")
            .await
            .unwrap();
        allow_event_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_events SET attempt_id = ? WHERE run_id = ? AND sequence = 1",
        )
        .bind(second.attempt_id.to_string())
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_events_after_a_terminal_lifecycle_event() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let dispatch = commit_dispatch(&fixture.store, claim).await.unwrap();
        let attempt_id = dispatch.attempt_id.clone();
        commit_terminal(
            &fixture.store,
            TerminalAuthority::Running(dispatch),
            TerminalIntent::Completed,
        )
        .await
        .unwrap();
        let created_at: String = sqlx::query_scalar(
            "SELECT created_at FROM quantum_run_events WHERE run_id = ? AND sequence = 3",
        )
        .bind(run.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        let (observation_json, observation_sha256) = canonical_json(
            &json!({"kind": "late", "body": null}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        let (terminal_json, terminal_sha256) =
            canonical_json(&json!({}), MAX_OBSERVATION_BYTES).unwrap();
        sqlx::query(
            "INSERT INTO quantum_run_events \
             (run_id, sequence, attempt_id, kind, payload_json, payload_sha256, created_at) \
             VALUES (?, 4, ?, 'observation', ?, ?, ?), \
                    (?, 5, ?, 'attempt_completed', ?, ?, ?)",
        )
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(observation_json)
        .bind(observation_sha256)
        .bind(&created_at)
        .bind(run.id.to_string())
        .bind(attempt_id.to_string())
        .bind(terminal_json)
        .bind(terminal_sha256)
        .bind(&created_at)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE quantum_runs SET next_event_sequence = 6 WHERE id = ?")
            .bind(run.id.to_string())
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_lifecycle_timestamps_that_do_not_match_attempts() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        commit_dispatch(&fixture.store, claim).await.unwrap();
        allow_event_mutation(&fixture.store).await;
        let future = (Utc::now() + Duration::minutes(1)).to_rfc3339();
        sqlx::query(
            "UPDATE quantum_run_events SET created_at = ? WHERE run_id = ? AND sequence IN (1, 2)",
        )
        .bind(future)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_retry_or_resume_as_the_first_attempt() {
        let retry_fixture = fixture().await;
        let retry_run = retry_fixture
            .store
            .ensure_quantum_run(&retry_fixture.authorization, &retry_fixture.graph)
            .await
            .unwrap();
        let retry = claimed(
            retry_fixture
                .store
                .claim_quantum_attempt(
                    &retry_run.id,
                    retry_run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        allow_attempt_mutation(&retry_fixture.store).await;
        allow_event_mutation(&retry_fixture.store).await;
        sqlx::query("UPDATE quantum_run_attempts SET operation = 'retry' WHERE id = ?")
            .bind(retry.attempt_id.to_string())
            .execute(&retry_fixture.store.pool)
            .await
            .unwrap();
        let (payload, digest) = canonical_json(
            &json!({"operation": "retry", "ordinal": 1}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 1",
        )
        .bind(payload)
        .bind(digest)
        .bind(retry_run.id.to_string())
        .execute(&retry_fixture.store.pool)
        .await
        .unwrap();
        restore_attempt_immutability(&retry_fixture.store).await;
        restore_event_immutability(&retry_fixture.store).await;
        assert!(!reopen_accepts(retry_fixture).await);

        let resume_fixture = fixture().await;
        let (resume_run, selected) = paused_with_attested_checkpoint(&resume_fixture).await;
        let first_attempt: String = sqlx::query_scalar(
            "SELECT id FROM quantum_run_attempts WHERE run_id = ? AND ordinal = 1",
        )
        .bind(resume_run.id.to_string())
        .fetch_one(&resume_fixture.store.pool)
        .await
        .unwrap();
        allow_attempt_mutation(&resume_fixture.store).await;
        allow_event_mutation(&resume_fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_attempts SET operation = 'resume', \
             resume_checkpoint_namespace = ?, resume_checkpoint_id = ? WHERE id = ?",
        )
        .bind(&selected.checkpoint_namespace)
        .bind(&selected.checkpoint_id)
        .bind(first_attempt)
        .execute(&resume_fixture.store.pool)
        .await
        .unwrap();
        let (payload, digest) = canonical_json(
            &json!({"operation": "resume", "ordinal": 1}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 1",
        )
        .bind(payload)
        .bind(digest)
        .bind(resume_run.id.to_string())
        .execute(&resume_fixture.store.pool)
        .await
        .unwrap();
        restore_attempt_immutability(&resume_fixture.store).await;
        restore_event_immutability(&resume_fixture.store).await;
        assert!(!reopen_accepts(resume_fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_a_successor_after_a_terminal_attempt() {
        let fixture = fixture().await;
        let (paused, selected) = paused_with_attested_checkpoint(&fixture).await;
        let resume = verified_resume_claim(&fixture, &paused, &selected).await;
        fixture
            .store
            .fail_verified_quantum_resume_before_dispatch(resume, "retry")
            .await
            .unwrap();
        let first_attempt: String = sqlx::query_scalar(
            "SELECT id FROM quantum_run_attempts WHERE run_id = ? AND ordinal = 1",
        )
        .bind(paused.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        allow_event_mutation(&fixture.store).await;
        sqlx::query("UPDATE quantum_run_attempts SET state = 'completed' WHERE id = ?")
            .bind(first_attempt)
            .execute(&fixture.store.pool)
            .await
            .unwrap();
        let (payload, digest) = canonical_json(&json!({}), MAX_OBSERVATION_BYTES).unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET kind = 'attempt_completed', payload_json = ?, \
             payload_sha256 = ? WHERE run_id = ? AND sequence = 3",
        )
        .bind(payload)
        .bind(digest)
        .bind(paused.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_resume_after_failed_before_dispatch() {
        let fixture = fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let first = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let retryable = fixture
            .store
            .fail_quantum_before_dispatch(&first, "retry")
            .await
            .unwrap();
        let retry = claimed(
            fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    retryable.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"retry"),
                )
                .await
                .unwrap(),
        );
        fixture
            .store
            .fail_quantum_before_dispatch(&retry, "retry again")
            .await
            .unwrap();
        let namespace = "work";
        let checkpoint_id = "synthetic";
        let checkpoint_map = json!({
            "configurable": {
                "thread_id": run.checkpoint_thread_id,
                "checkpoint_ns": namespace,
                "checkpoint_id": checkpoint_id,
            }
        });
        let (checkpoint_map_json, _) =
            canonical_json(&checkpoint_map, MAX_CHECKPOINT_MAP_BYTES).unwrap();
        let config_digest =
            checkpoint_config_digest(&run, namespace, checkpoint_id, &checkpoint_map_json);
        let claimed_at: String = sqlx::query_scalar(
            "SELECT created_at FROM quantum_run_events WHERE run_id = ? AND sequence = 1",
        )
        .bind(run.id.to_string())
        .fetch_one(&fixture.store.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO quantum_run_checkpoints \
             (run_id, checkpoint_namespace, checkpoint_id, attempt_id, \
              parent_checkpoint_namespace, parent_checkpoint_id, saver_kind, checkpoint_map_json, \
              checkpoint_config_sha256, metadata_sha256, observed_event_sequence, attached_at) \
             VALUES (?, ?, ?, ?, NULL, NULL, 'test_saver', ?, ?, ?, 1, ?)",
        )
        .bind(run.id.to_string())
        .bind(namespace)
        .bind(checkpoint_id)
        .bind(first.attempt_id.to_string())
        .bind(checkpoint_map_json)
        .bind(config_digest.as_str())
        .bind(Sha256Digest::of_bytes(b"metadata").as_str())
        .bind(claimed_at)
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        allow_attempt_mutation(&fixture.store).await;
        allow_event_mutation(&fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_attempts SET operation = 'resume', \
             resume_checkpoint_namespace = ?, resume_checkpoint_id = ? WHERE id = ?",
        )
        .bind(namespace)
        .bind(checkpoint_id)
        .bind(retry.attempt_id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        let (payload, digest) = canonical_json(
            &json!({"operation": "resume", "ordinal": 2}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 3",
        )
        .bind(payload)
        .bind(digest)
        .bind(run.id.to_string())
        .execute(&fixture.store.pool)
        .await
        .unwrap();
        restore_attempt_immutability(&fixture.store).await;
        restore_event_immutability(&fixture.store).await;
        assert!(!reopen_accepts(fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_retry_after_pause_and_mismatched_paused_pointer() {
        let pointer_fixture = fixture().await;
        let (first, _, pointer_run) =
            paused_twice_with_attested_checkpoints(&pointer_fixture).await;
        sqlx::query(
            "UPDATE quantum_runs SET resume_checkpoint_namespace = ?, resume_checkpoint_id = ? \
             WHERE id = ?",
        )
        .bind(&first.checkpoint_namespace)
        .bind(&first.checkpoint_id)
        .bind(pointer_run.id.to_string())
        .execute(&pointer_fixture.store.pool)
        .await
        .unwrap();
        assert!(!reopen_accepts(pointer_fixture).await);

        let retry_fixture = fixture().await;
        let (paused, selected) = paused_with_attested_checkpoint(&retry_fixture).await;
        let resume = verified_resume_claim(&retry_fixture, &paused, &selected).await;
        retry_fixture
            .store
            .fail_verified_quantum_resume_before_dispatch(resume, "retry")
            .await
            .unwrap();
        let resume_attempt_id: String = sqlx::query_scalar(
            "SELECT id FROM quantum_run_attempts WHERE run_id = ? AND ordinal = 2",
        )
        .bind(paused.id.to_string())
        .fetch_one(&retry_fixture.store.pool)
        .await
        .unwrap();
        allow_attempt_mutation(&retry_fixture.store).await;
        allow_event_mutation(&retry_fixture.store).await;
        sqlx::query(
            "UPDATE quantum_run_attempts SET operation = 'retry', \
             resume_checkpoint_namespace = NULL, resume_checkpoint_id = NULL WHERE id = ?",
        )
        .bind(resume_attempt_id)
        .execute(&retry_fixture.store.pool)
        .await
        .unwrap();
        let (payload, digest) = canonical_json(
            &json!({"operation": "retry", "ordinal": 2}),
            MAX_OBSERVATION_BYTES,
        )
        .unwrap();
        sqlx::query(
            "UPDATE quantum_run_events SET payload_json = ?, payload_sha256 = ? \
             WHERE run_id = ? AND sequence = 4",
        )
        .bind(payload)
        .bind(digest)
        .bind(paused.id.to_string())
        .execute(&retry_fixture.store.pool)
        .await
        .unwrap();
        restore_attempt_immutability(&retry_fixture.store).await;
        restore_event_immutability(&retry_fixture.store).await;
        assert!(!reopen_accepts(retry_fixture).await);
    }

    #[tokio::test]
    async fn reopen_rejects_invalid_stored_checkpoint_components() {
        for invalid in [String::new(), "x".repeat(513), "control\nvalue".into()] {
            let fixture = fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let (active, dispatch) = active_start_saver(&fixture, &run, b"start").await;
            let _ =
                attest_root_checkpoint(&fixture, &run, active, dispatch, "stored-checkpoint", 2)
                    .await;
            let map = json!({
                "configurable": {
                    "thread_id": run.checkpoint_thread_id,
                    "checkpoint_ns": invalid,
                    "checkpoint_id": "stored-checkpoint",
                }
            });
            let (map_json, _) = canonical_json(&map, MAX_CHECKPOINT_MAP_BYTES).unwrap();
            let digest = checkpoint_config_digest(&run, &invalid, "stored-checkpoint", &map_json);
            let mut connection = fixture.store.pool.acquire().await.unwrap();
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&mut *connection)
                .await
                .unwrap();
            sqlx::query("PRAGMA ignore_check_constraints = ON")
                .execute(&mut *connection)
                .await
                .unwrap();
            sqlx::query("DROP TRIGGER quantum_checkpoints_no_update")
                .execute(&mut *connection)
                .await
                .unwrap();
            sqlx::query(
                "UPDATE quantum_run_checkpoints SET checkpoint_namespace = ?, \
                 checkpoint_map_json = ?, checkpoint_config_sha256 = ? WHERE run_id = ?",
            )
            .bind(&invalid)
            .bind(map_json)
            .bind(digest.as_str())
            .bind(run.id.to_string())
            .execute(&mut *connection)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TRIGGER quantum_checkpoints_no_update BEFORE UPDATE ON \
                 quantum_run_checkpoints BEGIN SELECT RAISE(ABORT, \
                 'quantum checkpoints are immutable'); END",
            )
            .execute(&mut *connection)
            .await
            .unwrap();
            drop(connection);
            assert!(!reopen_accepts(fixture).await);
        }
    }

    #[tokio::test]
    async fn reopen_rejects_resume_values_on_start_and_retry_attempts() {
        let mut accepted = Vec::new();

        let start_fixture = fixture().await;
        let start_run = start_fixture
            .store
            .ensure_quantum_run(&start_fixture.authorization, &start_fixture.graph)
            .await
            .unwrap();
        let start = claimed(
            start_fixture
                .store
                .claim_quantum_attempt(
                    &start_run.id,
                    start_run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        corrupt_resume_value(&start_fixture.store, &start.attempt_id, &"aa".repeat(32)).await;
        accepted.push(reopen_accepts(start_fixture).await);

        let retry_fixture = fixture().await;
        let retry_run = retry_fixture
            .store
            .ensure_quantum_run(&retry_fixture.authorization, &retry_fixture.graph)
            .await
            .unwrap();
        let start = claimed(
            retry_fixture
                .store
                .claim_quantum_attempt(
                    &retry_run.id,
                    retry_run.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Start,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"start"),
                )
                .await
                .unwrap(),
        );
        let retryable = retry_fixture
            .store
            .fail_quantum_before_dispatch(&start, "retry")
            .await
            .unwrap();
        let retry = claimed(
            retry_fixture
                .store
                .claim_quantum_attempt(
                    &retry_run.id,
                    retryable.revision,
                    &RunRequestId::new(),
                    ClaimOperation::Retry,
                    &ProcessInstanceId::new(),
                    &Sha256Digest::of_bytes(b"retry"),
                )
                .await
                .unwrap(),
        );
        corrupt_resume_value(&retry_fixture.store, &retry.attempt_id, &"bb".repeat(32)).await;
        accepted.push(reopen_accepts(retry_fixture).await);

        assert_eq!(accepted, [false, false]);
    }
}
