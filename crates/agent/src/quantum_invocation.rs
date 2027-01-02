use std::time::Duration;
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

use futures::future::BoxFuture;
use quantum_agent_harness::{
    prelude::{Graph, messages},
    quantum_agent::pregel::Event,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::{
    evidence_chain,
    sandbox::work_runtime::WorkRuntimeBinding,
    work_service::{WorkServiceShutdown, WorkServiceShutdownReason},
    work_store::{
        QuantumCheckpointReceipt, QuantumRun, QuantumRunId, RunRequestId, Sha256Digest, ToolPhase,
    },
};

use crate::{
    sandbox::work_runtime::{WorkRuntimeKey, WorkRuntimeRegistry},
    work_store::{
        CancelCommitResolution, ClaimDecision, ClaimOperation, DurableGraphOutcome,
        DurableQuantumObservation, DurableQuestion, DurableQuestionOption,
        InvocationDispatchResolution, ObservationCommitResolution, PendingInvocationDispatch,
        PendingQuantumInvocationSeal, PreDispatchFailure, PreparedInvocationClaim,
        ProcessInstanceId, QuantumAttemptOperation, QuantumAttemptState, QuantumEventKind,
        QuantumRunError, QuantumSaverInvocation, SealedQuantumInvocation, TerminalAuthority,
        TerminalCommitResolution, TerminalIntent, VerifiedResumeClaimDecision, WorkStore,
    },
};
use quantum_agent_harness::{
    prelude::{Durability, Input, RunOpts, StreamCfg, StreamMode},
    quantum_agent::runtime::RunControl,
};

const MAX_ASSISTANT_TEXT_BYTES: usize = 16 * 1024;
const PROJECTION_QUEUE_CAPACITY: usize = 128;
const COMPLETED_INVOCATION_RETENTION: usize = 256;
const AUTHORITY_RETRY_LIMIT: usize = 3;
#[cfg(not(test))]
const FATAL_RUNNER_QUIESCENCE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const FATAL_RUNNER_QUIESCENCE_TIMEOUT: Duration = Duration::from_millis(50);

struct ProjectionGate {
    open: Mutex<bool>,
    failure: AtomicU8,
    failure_notify: tokio::sync::Notify,
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl ProjectionGate {
    fn new() -> Self {
        Self {
            open: Mutex::new(true),
            failure: AtomicU8::new(0),
            failure_notify: tokio::sync::Notify::new(),
        }
    }

    fn send(&self, sender: &mpsc::Sender<ProjectedEvent>, event: ProjectedEvent) {
        self.send_after_check(sender, event, || {});
    }

    fn send_after_check(
        &self,
        sender: &mpsc::Sender<ProjectedEvent>,
        event: ProjectedEvent,
        after_check: impl FnOnce(),
    ) {
        let mut open = self.open.lock().expect("projection gate poisoned");
        if !*open {
            return;
        }
        after_check();
        let failure = match sender.try_send(event) {
            Ok(()) => return,
            Err(mpsc::error::TrySendError::Full(_)) => 1,
            Err(mpsc::error::TrySendError::Closed(_)) => 2,
        };
        *open = false;
        if self
            .failure
            .compare_exchange(0, failure, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.failure_notify.notify_one();
        }
    }

    fn close(&self) {
        *self.open.lock().expect("projection gate poisoned") = false;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GraphCancelOrder {
    Running,
    ReturnedBeforeCancel,
    CancelCommittedBeforeReturn,
}

async fn stop_runner_and_fail<T>(
    runner: &mut tokio::task::JoinHandle<T>,
    control: &RunControl,
    reason: &'static str,
) -> ! {
    control.request_cancel(reason);
    if tokio::time::timeout(FATAL_RUNNER_QUIESCENCE_TIMEOUT, &mut *runner)
        .await
        .is_err()
    {
        runner.abort();
        let _ = runner.await;
    }
    panic!("graph runner lost durable authority: {reason}");
}

pub(crate) fn signal_durable_cancel(
    control: &RunControl,
    durable_reason: &mut Option<crate::work_store::CancelReason>,
    reason: crate::work_store::CancelReason,
) {
    if durable_reason.is_none() {
        *durable_reason = Some(reason);
        control.request_cancel(reason.as_str());
    }
}

pub(crate) trait QuantumGraphCatalog: Send + Sync + 'static {
    fn resolve(
        &self,
        pin: &crate::work_store::StoredGraphPin,
        runtime: Arc<WorkRuntimeBinding>,
    ) -> Result<Arc<Graph>, QuantumInvocationError>;
}

pub(crate) trait QuantumRuntimeBackend: Send + Sync + 'static {
    fn authorize<'a>(
        &'a self,
        work_id: &'a crate::work_store::WorkId,
        intent_id: &'a str,
    ) -> BoxFuture<'a, Result<WorkRuntimeKey, QuantumInvocationError>>;

    fn resolve<'a>(
        &'a self,
        pin: &'a crate::work_store::StoredGraphPin,
        expected: &'a WorkRuntimeKey,
        work_id: &'a crate::work_store::WorkId,
        intent_id: &'a str,
    ) -> BoxFuture<'a, Result<(WorkRuntimeKey, Arc<Graph>), QuantumInvocationError>>;
}

pub(crate) struct LiveQuantumRuntimeBackend {
    runtimes: Arc<WorkRuntimeRegistry>,
    graphs: Arc<dyn QuantumGraphCatalog>,
}

impl LiveQuantumRuntimeBackend {
    pub(crate) fn new(
        runtimes: Arc<WorkRuntimeRegistry>,
        graphs: Arc<dyn QuantumGraphCatalog>,
    ) -> Arc<Self> {
        Arc::new(Self { runtimes, graphs })
    }
}

impl QuantumRuntimeBackend for LiveQuantumRuntimeBackend {
    fn authorize<'a>(
        &'a self,
        work_id: &'a crate::work_store::WorkId,
        intent_id: &'a str,
    ) -> BoxFuture<'a, Result<WorkRuntimeKey, QuantumInvocationError>> {
        Box::pin(async move {
            self.runtimes
                .attach(work_id, intent_id)
                .await
                .map(|binding| binding.key().clone())
                .map_err(|_| QuantumInvocationError::RuntimeAuthorization)
        })
    }

    fn resolve<'a>(
        &'a self,
        pin: &'a crate::work_store::StoredGraphPin,
        expected: &'a WorkRuntimeKey,
        work_id: &'a crate::work_store::WorkId,
        intent_id: &'a str,
    ) -> BoxFuture<'a, Result<(WorkRuntimeKey, Arc<Graph>), QuantumInvocationError>> {
        Box::pin(async move {
            let binding = self
                .runtimes
                .attach(work_id, intent_id)
                .await
                .map_err(|_| QuantumInvocationError::RuntimeAuthorization)?;
            let key = binding.key().clone();
            if &key != expected {
                return Err(QuantumInvocationError::RuntimeAuthorization);
            }
            let graph = self.graphs.resolve(pin, binding)?;
            Ok((key, graph))
        })
    }
}

#[derive(Clone, Debug)]
pub struct QuantumInvocationRequest {
    pub run_id: QuantumRunId,
    pub expected_revision: u64,
    pub request_id: RunRequestId,
    pub operation: QuantumInvocationOperation,
}

#[derive(Clone, Debug)]
pub enum QuantumInvocationOperation {
    Start { input: Value },
    Retry { input: Value },
    Resume { value: Value },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuantumInvocationStatus {
    Preparing,
    Running { durable_event_sequence: u64 },
    Cancelling,
    Completed,
    Paused,
    Failed { code: String },
    Cancelled,
    OutcomeUnknown { reason: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuantumInvocationResult {
    Completed {
        run: QuantumRun,
    },
    Paused {
        run: QuantumRun,
        checkpoint: Box<QuantumCheckpointReceipt>,
    },
    Failed {
        run: QuantumRun,
        code: String,
    },
    Cancelled {
        run: QuantumRun,
    },
    OutcomeUnknown {
        run: QuantumRun,
        reason: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuantumInvocationError {
    RequestConflict,
    ActiveRun,
    InvokerUnavailable,
    OwnerStopped,
    CommandClosed,
    InvalidRequest,
    InvalidOperation,
    StaleRevision,
    MissingRun,
    RuntimeAuthorization,
    DurableState,
    GraphResolution,
    UnsupportedGraphRevision,
}

impl fmt::Display for QuantumInvocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::RequestConflict => "quantum invocation request conflicts with retained bytes",
            Self::ActiveRun => "quantum run already has an active owner",
            Self::InvokerUnavailable => "quantum invoker is unavailable",
            Self::OwnerStopped => "quantum invocation owner stopped",
            Self::CommandClosed => "quantum invocation command channel is closed",
            Self::InvalidRequest => "quantum invocation request is invalid",
            Self::InvalidOperation => "quantum operation is invalid for state",
            Self::StaleRevision => "quantum run revision is stale",
            Self::MissingRun => "quantum run is missing",
            Self::RuntimeAuthorization => "quantum runtime authorization is not live",
            Self::DurableState => "quantum durable state transition failed",
            Self::GraphResolution => "quantum graph resolution failed",
            Self::UnsupportedGraphRevision => "quantum graph revision is not supported",
        })
    }
}

impl std::error::Error for QuantumInvocationError {}

#[derive(Clone, Copy, Debug)]
enum InvocationCommand {
    Cancel,
}

type OwnerFuture = Pin<
    Box<
        dyn Future<Output = Result<QuantumInvocationResult, QuantumInvocationError>>
            + Send
            + 'static,
    >,
>;
trait InvocationOwner: Send + Sync + 'static {
    fn run(
        &self,
        request: QuantumInvocationRequest,
        status: watch::Sender<QuantumInvocationStatus>,
        commands: mpsc::Receiver<InvocationCommand>,
    ) -> OwnerFuture;
}

struct DurableInvocationOwner {
    store: WorkStore,
    process_id: ProcessInstanceId,
    runtime: Arc<dyn QuantumRuntimeBackend>,
}

impl InvocationOwner for DurableInvocationOwner {
    fn run(
        &self,
        request: QuantumInvocationRequest,
        status: watch::Sender<QuantumInvocationStatus>,
        commands: mpsc::Receiver<InvocationCommand>,
    ) -> OwnerFuture {
        let store = self.store.clone();
        let process_id = self.process_id.clone();
        let runtime = self.runtime.clone();
        Box::pin(async move {
            run_durable_owner(store, process_id, runtime, request, status, commands).await
        })
    }
}

#[cfg(test)]
struct TestInvocationOwner {
    run: Arc<dyn Fn(QuantumInvocationRequest) -> OwnerFuture + Send + Sync + 'static>,
}

#[cfg(test)]
impl InvocationOwner for TestInvocationOwner {
    fn run(
        &self,
        request: QuantumInvocationRequest,
        _status: watch::Sender<QuantumInvocationStatus>,
        _commands: mpsc::Receiver<InvocationCommand>,
    ) -> OwnerFuture {
        (self.run)(request)
    }
}

struct InvocationEntry {
    digest: Sha256Digest,
    status: watch::Receiver<QuantumInvocationStatus>,
    commands: mpsc::Sender<InvocationCommand>,
    completion: watch::Receiver<Option<Result<QuantumInvocationResult, QuantumInvocationError>>>,
    owner_abort: Mutex<Option<tokio::task::AbortHandle>>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[derive(Default)]
struct InvocationRegistry {
    entries: HashMap<(QuantumRunId, RunRequestId), Arc<InvocationEntry>>,
    active: HashMap<QuantumRunId, (RunRequestId, Sha256Digest)>,
    completed: VecDeque<(QuantumRunId, RunRequestId)>,
}

struct InvokerInner {
    registry: Mutex<InvocationRegistry>,
    unavailable: AtomicBool,
    owner: Arc<dyn InvocationOwner>,
    shutdown: WorkServiceShutdown,
}

#[derive(Clone)]
pub struct QuantumInvoker {
    inner: Arc<InvokerInner>,
}

pub struct QuantumInvocation {
    run_id: QuantumRunId,
    status: watch::Receiver<QuantumInvocationStatus>,
    commands: mpsc::Sender<InvocationCommand>,
    completion: watch::Receiver<Option<Result<QuantumInvocationResult, QuantumInvocationError>>>,
}

impl QuantumInvocationRequest {
    pub(crate) fn digest(&self) -> Result<Sha256Digest, QuantumInvocationError> {
        let (operation, value) = match &self.operation {
            QuantumInvocationOperation::Start { input } => ("start", input),
            QuantumInvocationOperation::Retry { input } => ("retry", input),
            QuantumInvocationOperation::Resume { value } => ("resume", value),
        };
        let canonical = evidence_chain::canonical_json(&json!({
            "run_id": self.run_id.to_string(),
            "expected_revision": self.expected_revision,
            "request_id": self.request_id.to_string(),
            "operation": operation,
            "value": value,
        }))
        .map_err(|_| QuantumInvocationError::InvalidRequest)?;
        Ok(Sha256Digest::of_bytes(canonical.as_bytes()))
    }
}

impl QuantumInvoker {
    pub(crate) fn new(
        store: WorkStore,
        process_id: ProcessInstanceId,
        runtime: Arc<dyn QuantumRuntimeBackend>,
        shutdown: WorkServiceShutdown,
    ) -> Result<Self, QuantumInvocationError> {
        Ok(Self {
            inner: Arc::new(InvokerInner {
                registry: Mutex::new(InvocationRegistry::default()),
                unavailable: AtomicBool::new(false),
                owner: Arc::new(DurableInvocationOwner {
                    store,
                    process_id,
                    runtime,
                }),
                shutdown,
            }),
        })
    }

    #[cfg(test)]
    fn new_for_test(
        owner: Arc<dyn Fn(QuantumInvocationRequest) -> OwnerFuture + Send + Sync + 'static>,
    ) -> Self {
        let shutdown = WorkServiceShutdown::new();
        Self {
            inner: Arc::new(InvokerInner {
                registry: Mutex::new(InvocationRegistry::default()),
                unavailable: AtomicBool::new(false),
                owner: Arc::new(TestInvocationOwner { run: owner }),
                shutdown,
            }),
        }
    }

    #[cfg(test)]
    fn shutdown_signal(&self) -> watch::Receiver<Option<WorkServiceShutdownReason>> {
        self.inner.shutdown.subscribe()
    }

    pub fn invoke(
        &self,
        request: QuantumInvocationRequest,
    ) -> Result<QuantumInvocation, QuantumInvocationError> {
        if self.inner.unavailable.load(Ordering::Acquire) {
            return Err(QuantumInvocationError::InvokerUnavailable);
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| QuantumInvocationError::InvokerUnavailable)?;
        let digest = request.digest()?;
        let key = (request.run_id.clone(), request.request_id.clone());
        let mut registry = self
            .inner
            .registry
            .lock()
            .map_err(|_| QuantumInvocationError::InvokerUnavailable)?;
        if self.inner.unavailable.load(Ordering::Acquire) {
            return Err(QuantumInvocationError::InvokerUnavailable);
        }
        if let Some(entry) = registry.entries.get(&key) {
            if entry.digest != digest {
                return Err(QuantumInvocationError::RequestConflict);
            }
            return Ok(invocation_from_entry(request.run_id, entry));
        }
        if registry.active.contains_key(&request.run_id) {
            return Err(QuantumInvocationError::ActiveRun);
        }
        let (status_tx, status) = watch::channel(QuantumInvocationStatus::Preparing);
        let (commands, command_rx) = mpsc::channel(8);
        let (completion_tx, completion) = watch::channel(None);
        let entry = Arc::new(InvocationEntry {
            digest: digest.clone(),
            status,
            commands,
            completion,
            owner_abort: Mutex::new(None),
            supervisor: Mutex::new(None),
        });
        registry.entries.insert(key, entry.clone());
        registry
            .active
            .insert(request.run_id.clone(), (request.request_id.clone(), digest));
        drop(registry);

        let owner = self.inner.owner.clone();
        let inner = self.inner.clone();
        let owner_request = request.clone();
        let run_id = request.run_id.clone();
        let request_id = request.request_id.clone();
        let owner_task = runtime.spawn(owner.run(owner_request, status_tx.clone(), command_rx));
        *entry
            .owner_abort
            .lock()
            .map_err(|_| QuantumInvocationError::InvokerUnavailable)? =
            Some(owner_task.abort_handle());
        let supervisor = runtime.spawn(async move {
            let result = match owner_task.await {
                Ok(Err(QuantumInvocationError::DurableState)) | Err(_) => {
                    inner.unavailable.store(true, Ordering::Release);
                    inner
                        .shutdown
                        .request(WorkServiceShutdownReason::QuantumOwnerFailed);
                    let _ = status_tx.send(QuantumInvocationStatus::OutcomeUnknown {
                        reason: "owner_task_lost".into(),
                    });
                    Err(QuantumInvocationError::InvokerUnavailable)
                }
                Ok(result) => result,
            };
            if let Ok(mut registry) = inner.registry.lock()
                && registry
                    .active
                    .get(&run_id)
                    .is_some_and(|(active_request, _)| active_request == &request_id)
            {
                registry.active.remove(&run_id);
                registry
                    .completed
                    .push_back((run_id.clone(), request_id.clone()));
                while registry.completed.len() > COMPLETED_INVOCATION_RETENTION {
                    if let Some(expired) = registry.completed.pop_front() {
                        registry.entries.remove(&expired);
                    }
                }
            }
            let _ = completion_tx.send(Some(result));
        });
        *entry
            .supervisor
            .lock()
            .map_err(|_| QuantumInvocationError::InvokerUnavailable)? = Some(supervisor);
        Ok(invocation_from_entry(request.run_id, &entry))
    }

    #[cfg(test)]
    fn abort_owner(&self, run_id: &QuantumRunId, request_id: &RunRequestId) {
        let registry = self.inner.registry.lock().unwrap();
        let entry = registry
            .entries
            .get(&(run_id.clone(), request_id.clone()))
            .expect("owner registry entry");
        entry
            .owner_abort
            .lock()
            .unwrap()
            .as_ref()
            .expect("owner abort handle")
            .abort();
    }
}

fn invocation_from_entry(run_id: QuantumRunId, entry: &InvocationEntry) -> QuantumInvocation {
    QuantumInvocation {
        run_id,
        status: entry.status.clone(),
        commands: entry.commands.clone(),
        completion: entry.completion.clone(),
    }
}

impl QuantumInvocation {
    pub fn run_id(&self) -> &QuantumRunId {
        &self.run_id
    }

    pub fn status(&self) -> QuantumInvocationStatus {
        self.status.borrow().clone()
    }

    pub async fn changed(&mut self) -> Result<QuantumInvocationStatus, QuantumInvocationError> {
        self.status
            .changed()
            .await
            .map_err(|_| QuantumInvocationError::OwnerStopped)?;
        let status = self.status.borrow_and_update().clone();
        Ok(status)
    }

    pub async fn request_cancel(&self) -> Result<(), QuantumInvocationError> {
        self.commands
            .send(InvocationCommand::Cancel)
            .await
            .map_err(|_| QuantumInvocationError::CommandClosed)
    }

    /// Let API callers observe pre-dispatch rejection, without waiting for the graph.
    pub(crate) async fn wait_until_prepared(&mut self) -> Result<(), QuantumInvocationError> {
        loop {
            if let Some(result) = self.completion.borrow().as_ref() {
                return result.as_ref().map(|_| ()).map_err(Clone::clone);
            }
            if matches!(
                self.status(),
                QuantumInvocationStatus::Running { .. } | QuantumInvocationStatus::Cancelling
            ) {
                return Ok(());
            }
            tokio::select! {
                result = self.completion.changed() => {
                    result.map_err(|_| QuantumInvocationError::OwnerStopped)?;
                }
                result = self.status.changed() => {
                    if result.is_err() {
                        self.completion.changed().await
                            .map_err(|_| QuantumInvocationError::OwnerStopped)?;
                    }
                }
            }
        }
    }

    pub async fn wait(mut self) -> Result<QuantumInvocationResult, QuantumInvocationError> {
        loop {
            if let Some(result) = self.completion.borrow().clone() {
                return result;
            }
            self.completion
                .changed()
                .await
                .map_err(|_| QuantumInvocationError::OwnerStopped)?;
        }
    }
}

struct InvocationLaunch {
    pending: PendingInvocationDispatch,
    input: Input,
    opts: RunOpts,
}

fn runtime_matches(run: &QuantumRun, key: &WorkRuntimeKey) -> bool {
    run.work_id == key.work_id
        && run.intent_id == key.intent_id
        && run.binding_digest == key.binding_digest
        && run.runtime_generation == key.runtime_generation
}

pub(crate) async fn reject_claim(
    store: &WorkStore,
    mut pending: PendingInvocationDispatch,
    reason: PreDispatchFailure,
) -> Result<(), QuantumInvocationError> {
    for attempt in 0..AUTHORITY_RETRY_LIMIT {
        if store
            .commit_invocation_rejection(&mut pending, reason)
            .await
            .is_err()
            && store
                .resolve_invocation_rejection(&mut pending)
                .await
                .is_err()
        {
            panic!("pre-dispatch rejection authority became indeterminate");
        }
        match pending
            .finish()
            .map_err(|_| QuantumInvocationError::DurableState)?
        {
            InvocationDispatchResolution::Closed => return Ok(()),
            InvocationDispatchResolution::Claimed(claim) => {
                if attempt + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(QuantumInvocationError::DurableState);
                }
                pending = claim.into_pending_dispatch();
                tokio::task::yield_now().await;
            }
            InvocationDispatchResolution::Dispatched { .. } => {
                panic!("pre-dispatch rejection resolved as dispatched");
            }
        }
    }
    unreachable!("bounded rejection retry exhausted without returning")
}

pub(crate) async fn dispatch_claim(
    store: &WorkStore,
    mut pending: PendingInvocationDispatch,
) -> Result<
    (
        crate::work_store::DispatchedAttempt,
        crate::work_store::ActiveQuantumSaver,
    ),
    QuantumInvocationError,
> {
    for retry in 0..AUTHORITY_RETRY_LIMIT {
        if store
            .commit_invocation_dispatch(&mut pending)
            .await
            .is_err()
            && store
                .resolve_invocation_dispatch(&mut pending)
                .await
                .is_err()
        {
            panic!("invocation dispatch authority became indeterminate");
        }
        match pending
            .finish()
            .map_err(|_| QuantumInvocationError::DurableState)?
        {
            InvocationDispatchResolution::Dispatched { dispatch, saver } => {
                return Ok((dispatch, *saver));
            }
            InvocationDispatchResolution::Claimed(claim) => {
                if retry + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(QuantumInvocationError::DurableState);
                }
                pending = claim.into_pending_dispatch();
                tokio::task::yield_now().await;
            }
            InvocationDispatchResolution::Closed => {
                return Err(QuantumInvocationError::DurableState);
            }
        }
    }
    unreachable!("bounded dispatch retry exhausted without returning")
}

/// Only pre-claim rejections are recoverable. Once authority has been issued,
/// capability/storage failures must still stop the owner and its supervisor.
fn claim_error(error: QuantumRunError) -> QuantumInvocationError {
    match error {
        QuantumRunError::MissingRun => QuantumInvocationError::MissingRun,
        QuantumRunError::InvalidOperation => QuantumInvocationError::InvalidOperation,
        QuantumRunError::StaleRevision => QuantumInvocationError::StaleRevision,
        QuantumRunError::ActiveAttempt => QuantumInvocationError::ActiveRun,
        QuantumRunError::RequestConflict => QuantumInvocationError::RequestConflict,
        _ => QuantumInvocationError::DurableState,
    }
}

fn validate_invocation_state(
    run: &QuantumRun,
    expected_revision: u64,
    operation: &QuantumInvocationOperation,
) -> Result<(), QuantumInvocationError> {
    if run.revision != expected_revision {
        return Err(QuantumInvocationError::StaleRevision);
    }
    if run.active_attempt_id.is_some() {
        return Err(QuantumInvocationError::ActiveRun);
    }
    if !matches!(
        (operation, run.state),
        (
            QuantumInvocationOperation::Start { .. },
            crate::work_store::QuantumRunState::Ready
        ) | (
            QuantumInvocationOperation::Retry { .. },
            crate::work_store::QuantumRunState::Retryable
        ) | (
            QuantumInvocationOperation::Resume { .. },
            crate::work_store::QuantumRunState::Paused
        )
    ) {
        return Err(QuantumInvocationError::InvalidOperation);
    }
    Ok(())
}

fn closed_for_event_capacity(
    run: QuantumRun,
    status: &watch::Sender<QuantumInvocationStatus>,
) -> QuantumInvocationResult {
    let reason = "insufficient_event_capacity".to_owned();
    let _ = status.send(QuantumInvocationStatus::OutcomeUnknown {
        reason: reason.clone(),
    });
    QuantumInvocationResult::OutcomeUnknown { run, reason }
}

async fn run_durable_owner(
    store: WorkStore,
    process_id: ProcessInstanceId,
    runtime: Arc<dyn QuantumRuntimeBackend>,
    request: QuantumInvocationRequest,
    status: watch::Sender<QuantumInvocationStatus>,
    commands: mpsc::Receiver<InvocationCommand>,
) -> Result<QuantumInvocationResult, QuantumInvocationError> {
    let run = store
        .quantum_run(&request.run_id)
        .await
        .map_err(|_| QuantumInvocationError::DurableState)?
        .ok_or(QuantumInvocationError::MissingRun)?;
    if let Some(replay) = durable_request_replay(&store, &run, &request, &status).await? {
        return Ok(replay);
    }
    validate_invocation_state(&run, request.expected_revision, &request.operation)?;
    let first = runtime.authorize(&run.work_id, &run.intent_id).await?;
    if !runtime_matches(&run, &first) {
        return Err(QuantumInvocationError::RuntimeAuthorization);
    }
    let prepared = store
        .prepare_quantum_saver(&run)
        .await
        .map_err(claim_error)?;
    let request_digest = request.digest()?;
    let launch = match request.operation {
        QuantumInvocationOperation::Start { input } => {
            match store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &request.request_id,
                    ClaimOperation::Start,
                    &process_id,
                    &request_digest,
                )
                .await
                .map_err(claim_error)?
            {
                ClaimDecision::Claimed(claim) => InvocationLaunch {
                    pending: PreparedInvocationClaim::Fresh {
                        claim,
                        saver: Box::new(prepared),
                    }
                    .into_pending_dispatch(),
                    input: Input::Value(input),
                    opts: RunOpts::default(),
                },
                ClaimDecision::Replay(_) => {
                    let replay = QuantumInvocationRequest {
                        operation: QuantumInvocationOperation::Start { input },
                        ..request
                    };
                    return durable_request_replay(&store, &run, &replay, &status)
                        .await?
                        .ok_or(QuantumInvocationError::RequestConflict);
                }
                ClaimDecision::Closed(run) => {
                    return Ok(closed_for_event_capacity(run, &status));
                }
            }
        }
        QuantumInvocationOperation::Retry { input } => {
            match store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &request.request_id,
                    ClaimOperation::Retry,
                    &process_id,
                    &request_digest,
                )
                .await
                .map_err(claim_error)?
            {
                ClaimDecision::Claimed(claim) => InvocationLaunch {
                    pending: PreparedInvocationClaim::Fresh {
                        claim,
                        saver: Box::new(prepared),
                    }
                    .into_pending_dispatch(),
                    input: Input::Value(input),
                    opts: RunOpts::default(),
                },
                ClaimDecision::Replay(_) => {
                    let replay = QuantumInvocationRequest {
                        operation: QuantumInvocationOperation::Retry { input },
                        ..request
                    };
                    return durable_request_replay(&store, &run, &replay, &status)
                        .await?
                        .ok_or(QuantumInvocationError::RequestConflict);
                }
                ClaimDecision::Closed(run) => {
                    return Ok(closed_for_event_capacity(run, &status));
                }
            }
        }
        QuantumInvocationOperation::Resume { value } => {
            let receipt = store
                .quantum_resume_checkpoint(&run)
                .await
                .map_err(claim_error)?;
            let verified = prepared
                .verify_resume_checkpoint(&receipt)
                .await
                .map_err(claim_error)?;
            let canonical = evidence_chain::canonical_json(&value)
                .map_err(|_| QuantumInvocationError::InvalidRequest)?;
            let resume_digest = Sha256Digest::of_bytes(canonical.as_bytes());
            let decision = store
                .claim_verified_quantum_resume(
                    &run.id,
                    run.revision,
                    &request.request_id,
                    verified,
                    Some(&resume_digest),
                    &process_id,
                    &request_digest,
                )
                .await
                .map_err(claim_error)?;
            let claim = match decision {
                VerifiedResumeClaimDecision::Claimed(claim) => claim,
                VerifiedResumeClaimDecision::Replay(_) => {
                    let replay = QuantumInvocationRequest {
                        operation: QuantumInvocationOperation::Resume { value },
                        ..request
                    };
                    return durable_request_replay(&store, &run, &replay, &status)
                        .await?
                        .ok_or(QuantumInvocationError::RequestConflict);
                }
                VerifiedResumeClaimDecision::Closed(run) => {
                    return Ok(closed_for_event_capacity(run, &status));
                }
            };
            let config: Value = serde_json::from_str(&receipt.checkpoint_map_json)
                .map_err(|_| QuantumInvocationError::DurableState)?;
            let opts = RunOpts {
                strict_resume: true,
                checkpoint_id: Some(receipt.checkpoint_id.clone()),
                checkpoint_ns: (!receipt.checkpoint_namespace.is_empty())
                    .then(|| receipt.checkpoint_namespace.clone()),
                checkpoint_map: config
                    .pointer("/decepticon/checkpoint_map")
                    .and_then(Value::as_object)
                    .cloned(),
                ..RunOpts::default()
            };
            InvocationLaunch {
                pending: PreparedInvocationClaim::Resume(claim).into_pending_dispatch(),
                input: Input::Resume(value),
                opts,
            }
        }
    };

    let InvocationLaunch {
        pending,
        input,
        mut opts,
    } = launch;

    let graph = match runtime
        .resolve(&run.graph, &first, &run.work_id, &run.intent_id)
        .await
    {
        Ok((key, graph)) if runtime_matches(&run, &key) => graph,
        Ok(_) | Err(QuantumInvocationError::RuntimeAuthorization) => {
            reject_claim(&store, pending, PreDispatchFailure::RuntimeAuthorization).await?;
            return Err(QuantumInvocationError::RuntimeAuthorization);
        }
        Err(error) => {
            reject_claim(&store, pending, PreDispatchFailure::GraphResolution).await?;
            return Err(error);
        }
    };
    let coordinator_steps = crate::step_budget::configured_steps(
        std::env::var("DECEPTICON_RECURSION_LIMIT").ok().as_deref(),
    );
    let hooks = crate::step_budget::hook_node_counts(graph.nodes.keys().map(String::as_str));
    opts.recursion_limit =
        crate::step_budget::effective_recursion_limit(coordinator_steps, Some(hooks)) as i64;
    let (dispatch, active) = dispatch_claim(&store, pending).await?;
    let control = Arc::new(RunControl::default());
    opts.durability = Durability::Sync;
    opts.control = Some(control.clone());
    opts.stream = StreamCfg::new(&[
        StreamMode::Updates,
        StreamMode::Messages,
        StreamMode::Tools,
        StreamMode::Custom,
    ])
    .with_subgraphs(true);
    opts.run_id = Some(dispatch.attempt_id().to_string());
    let _ = status.send(QuantumInvocationStatus::Running {
        durable_event_sequence: dispatch.last_event_sequence(),
    });
    run_graph_owner(GraphOwnerInvocation {
        store,
        dispatch,
        active,
        graph,
        input,
        opts,
        control,
        status,
        commands,
    })
    .await
}

pub(crate) async fn durable_request_replay(
    store: &WorkStore,
    run: &QuantumRun,
    request: &QuantumInvocationRequest,
    status: &watch::Sender<QuantumInvocationStatus>,
) -> Result<Option<QuantumInvocationResult>, QuantumInvocationError> {
    let (operation, resume_value_sha256) = match &request.operation {
        QuantumInvocationOperation::Start { .. } => (QuantumAttemptOperation::Start, None),
        QuantumInvocationOperation::Retry { .. } => (QuantumAttemptOperation::Retry, None),
        QuantumInvocationOperation::Resume { value } => {
            let canonical = evidence_chain::canonical_json(value)
                .map_err(|_| QuantumInvocationError::InvalidRequest)?;
            (
                QuantumAttemptOperation::Resume,
                Some(Sha256Digest::of_bytes(canonical.as_bytes())),
            )
        }
    };
    let request_digest = request.digest()?;
    let replay = match store
        .quantum_request_replay_snapshot(
            &run.id,
            &request.request_id,
            &request_digest,
            operation,
            resume_value_sha256.as_ref(),
        )
        .await
    {
        Ok(replay) => replay,
        Err(QuantumRunError::RequestConflict) => {
            return Err(QuantumInvocationError::RequestConflict);
        }
        Err(_) => return Err(QuantumInvocationError::DurableState),
    };
    let Some(replay) = replay else {
        return Ok(None);
    };
    if replay.run.latest_attempt_ordinal != replay.attempt.ordinal {
        return Err(QuantumInvocationError::RequestConflict);
    }
    let replay_result = match (replay.attempt.state, replay.terminal_event.kind) {
        (QuantumAttemptState::Completed, QuantumEventKind::AttemptCompleted) => {
            if replay.run.state != crate::work_store::QuantumRunState::Completed {
                return Err(QuantumInvocationError::DurableState);
            }
            let _ = status.send(QuantumInvocationStatus::Completed);
            QuantumInvocationResult::Completed {
                run: replay.run.clone(),
            }
        }
        (QuantumAttemptState::Paused, QuantumEventKind::AttemptPaused) => {
            let checkpoint = replay
                .checkpoint
                .ok_or(QuantumInvocationError::DurableState)?;
            if replay.run.state != crate::work_store::QuantumRunState::Paused
                || replay.run.resume_checkpoint.as_ref()
                    != Some(&(
                        checkpoint.checkpoint_namespace.clone(),
                        checkpoint.checkpoint_id.clone(),
                    ))
            {
                return Err(QuantumInvocationError::DurableState);
            }
            let _ = status.send(QuantumInvocationStatus::Paused);
            QuantumInvocationResult::Paused {
                run: replay.run.clone(),
                checkpoint: Box::new(checkpoint),
            }
        }
        (
            QuantumAttemptState::FailedBeforeDispatch | QuantumAttemptState::FailedAfterDispatch,
            QuantumEventKind::FailedBeforeDispatch | QuantumEventKind::AttemptFailed,
        ) => {
            let expected = match replay.attempt.state {
                QuantumAttemptState::FailedBeforeDispatch => {
                    crate::work_store::QuantumRunState::Retryable
                }
                QuantumAttemptState::FailedAfterDispatch => {
                    crate::work_store::QuantumRunState::Failed
                }
                _ => unreachable!(),
            };
            if replay.run.state != expected {
                return Err(QuantumInvocationError::DurableState);
            }
            let code = replay.terminal_event.payload["code"]
                .as_str()
                .or_else(|| replay.terminal_event.payload["reason"].as_str())
                .unwrap_or("graph_failed")
                .to_owned();
            let _ = status.send(QuantumInvocationStatus::Failed { code: code.clone() });
            QuantumInvocationResult::Failed {
                run: replay.run.clone(),
                code,
            }
        }
        (QuantumAttemptState::Cancelled, QuantumEventKind::AttemptCancelled) => {
            if replay.run.state != crate::work_store::QuantumRunState::Cancelled {
                return Err(QuantumInvocationError::DurableState);
            }
            let _ = status.send(QuantumInvocationStatus::Cancelled);
            QuantumInvocationResult::Cancelled {
                run: replay.run.clone(),
            }
        }
        (QuantumAttemptState::OutcomeUnknown, QuantumEventKind::OutcomeUnknown) => {
            if replay.run.state != crate::work_store::QuantumRunState::OutcomeUnknown {
                return Err(QuantumInvocationError::DurableState);
            }
            let reason = replay.terminal_event.payload["reason"]
                .as_str()
                .unwrap_or("outcome_unknown")
                .to_owned();
            let _ = status.send(QuantumInvocationStatus::OutcomeUnknown {
                reason: reason.clone(),
            });
            QuantumInvocationResult::OutcomeUnknown {
                run: replay.run.clone(),
                reason,
            }
        }
        (
            QuantumAttemptState::Claimed
            | QuantumAttemptState::Dispatched
            | QuantumAttemptState::CancelRequested,
            _,
        ) => {
            return Err(QuantumInvocationError::ActiveRun);
        }
        _ => return Err(QuantumInvocationError::DurableState),
    };
    Ok(Some(replay_result))
}

pub(crate) enum OwnerAuthority {
    Running(crate::work_store::DispatchedAttempt),
    Cancelling(crate::work_store::CancelRequestedAttempt),
}

#[derive(Debug)]
pub(crate) enum ProjectionCommitFailure {
    DefiniteAbsent(crate::work_store::DispatchedAttempt),
    Indeterminate,
}

pub(crate) async fn commit_projection(
    store: &WorkStore,
    mut dispatch: crate::work_store::DispatchedAttempt,
    event: ProjectedEvent,
) -> Result<OwnerAuthority, ProjectionCommitFailure> {
    let mut observation = event;
    bound_observation(&mut observation);
    match observation.validate() {
        Ok(()) => {}
        Err(QuantumRunError::Store(crate::work_store::WorkStoreError::InvalidInput(_))) => {
            // External observations are advisory; reject malformed envelopes before
            // consuming the dispatch capability. Storage/authority failures below
            // still take the fatal reconciliation path.
            return Ok(OwnerAuthority::Running(dispatch));
        }
        Err(_) => return Err(ProjectionCommitFailure::Indeterminate),
    }
    for attempt in 0..AUTHORITY_RETRY_LIMIT {
        let mut pending = dispatch
            .prepare_observation(&observation)
            .unwrap_or_else(|_| panic!("projected observation violated its durable bounds"));
        if store
            .commit_quantum_observation(&mut pending)
            .await
            .is_err()
            && store
                .resolve_quantum_observation(&mut pending)
                .await
                .is_err()
        {
            return Err(ProjectionCommitFailure::Indeterminate);
        }
        match pending.finish().expect("resolved observation authority") {
            ObservationCommitResolution::Recorded(dispatch) => {
                return Ok(OwnerAuthority::Running(dispatch));
            }
            ObservationCommitResolution::CancelRequested(cancel) => {
                return Ok(OwnerAuthority::Cancelling(cancel));
            }
            ObservationCommitResolution::Absent(retry_dispatch) => {
                if attempt + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(ProjectionCommitFailure::DefiniteAbsent(retry_dispatch));
                }
                dispatch = retry_dispatch;
                tokio::task::yield_now().await;
            }
        }
    }
    unreachable!("bounded observation retry exhausted without returning")
}

async fn commit_projection_with_persistence_cancel(
    store: &WorkStore,
    dispatch: crate::work_store::DispatchedAttempt,
    event: ProjectedEvent,
) -> Result<(OwnerAuthority, Option<crate::work_store::CancelReason>), QuantumInvocationError> {
    match commit_projection(store, dispatch, event).await {
        Ok(authority @ OwnerAuthority::Running(_)) => Ok((authority, None)),
        Ok(authority @ OwnerAuthority::Cancelling(_)) => Ok((
            authority,
            Some(crate::work_store::CancelReason::EventBudgetExhausted),
        )),
        Err(ProjectionCommitFailure::DefiniteAbsent(dispatch)) => request_cancel(
            store,
            OwnerAuthority::Running(dispatch),
            crate::work_store::CancelReason::EventPersistenceFailed,
        )
        .await
        .map(|authority| {
            (
                authority,
                Some(crate::work_store::CancelReason::EventPersistenceFailed),
            )
        }),
        Err(ProjectionCommitFailure::Indeterminate) => Err(QuantumInvocationError::DurableState),
    }
}

pub(crate) async fn request_cancel(
    store: &WorkStore,
    authority: OwnerAuthority,
    reason: crate::work_store::CancelReason,
) -> Result<OwnerAuthority, QuantumInvocationError> {
    let OwnerAuthority::Running(dispatch) = authority else {
        return Ok(authority);
    };
    let mut dispatch = dispatch;
    for attempt in 0..AUTHORITY_RETRY_LIMIT {
        let mut pending = dispatch
            .prepare_cancel(reason)
            .map_err(|_| QuantumInvocationError::DurableState)?;
        if store.commit_quantum_cancel(&mut pending).await.is_err()
            && store.resolve_quantum_cancel(&mut pending).await.is_err()
        {
            panic!("cancel authority became indeterminate");
        }
        match pending.finish().expect("resolved cancel authority") {
            CancelCommitResolution::Requested(cancel) => {
                return Ok(OwnerAuthority::Cancelling(cancel));
            }
            CancelCommitResolution::Absent(retry) => {
                if attempt + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(QuantumInvocationError::DurableState);
                }
                dispatch = retry;
                tokio::task::yield_now().await;
            }
        }
    }
    unreachable!("bounded cancel retry exhausted without returning")
}

pub(crate) async fn close_terminal(
    store: &WorkStore,
    mut authority: TerminalAuthority,
    intent: TerminalIntent,
) -> Result<QuantumRun, QuantumInvocationError> {
    for attempt in 0..AUTHORITY_RETRY_LIMIT {
        let mut pending = authority
            .prepare_terminal(intent.clone())
            .map_err(|_| QuantumInvocationError::DurableState)?;
        if store.commit_quantum_terminal(&mut pending).await.is_err()
            && store.resolve_quantum_terminal(&mut pending).await.is_err()
        {
            panic!("terminal authority became indeterminate");
        }
        match pending
            .finish()
            .map_err(|_| QuantumInvocationError::DurableState)?
        {
            TerminalCommitResolution::Closed(run) => return Ok(*run),
            TerminalCommitResolution::Active(retry) => {
                if attempt + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(QuantumInvocationError::DurableState);
                }
                authority = retry;
                tokio::task::yield_now().await;
            }
        }
    }
    unreachable!("bounded terminal retry exhausted without returning")
}

pub(crate) async fn seal_invocation(
    store: &WorkStore,
    saver: crate::work_store::QuiescentQuantumSaver,
    dispatch: crate::work_store::DispatchedAttempt,
    outcome: DurableGraphOutcome,
) -> Result<SealedQuantumInvocation, QuantumInvocationError> {
    let observed = dispatch.last_event_sequence();
    let mut pending = PendingQuantumInvocationSeal::begin(saver, dispatch, observed, outcome)
        .map_err(|_| QuantumInvocationError::DurableState)?;
    if store
        .commit_quantum_invocation_seal(&mut pending)
        .await
        .is_err()
        && store
            .resolve_quantum_invocation_seal(&mut pending)
            .await
            .is_err()
    {
        panic!("invocation seal authority became indeterminate");
    }
    pending
        .finish()
        .map_err(|_| QuantumInvocationError::DurableState)
}

pub(crate) async fn commit_graph_stop(
    store: &WorkStore,
    mut dispatch: crate::work_store::DispatchedAttempt,
    outcome: DurableGraphOutcome,
) -> Result<ObservationCommitResolution, QuantumInvocationError> {
    for attempt in 0..AUTHORITY_RETRY_LIMIT {
        let mut pending = dispatch
            .prepare_observation(DurableQuantumObservation::GraphStopped { outcome })
            .expect("graph stop must fit the reserved event budget");
        if store
            .commit_quantum_observation(&mut pending)
            .await
            .is_err()
            && store
                .resolve_quantum_observation(&mut pending)
                .await
                .is_err()
        {
            panic!("graph stop authority became indeterminate");
        }
        match pending.finish().expect("resolved graph stop authority") {
            ObservationCommitResolution::Absent(retry) => {
                if attempt + 1 == AUTHORITY_RETRY_LIMIT {
                    return Err(QuantumInvocationError::DurableState);
                }
                dispatch = retry;
                tokio::task::yield_now().await;
            }
            resolution => return Ok(resolution),
        }
    }
    unreachable!("bounded graph-stop retry exhausted without returning")
}

pub(crate) async fn finish_graph_invocation(
    store: &WorkStore,
    authority: OwnerAuthority,
    invocation: QuantumSaverInvocation,
    cancel_order: GraphCancelOrder,
    status: watch::Sender<QuantumInvocationStatus>,
) -> Result<QuantumInvocationResult, QuantumInvocationError> {
    match authority {
        OwnerAuthority::Cancelling(cancel) => {
            let cancelled_by_graph = matches!(
                invocation.graph,
                Err(quantum_agent_harness::prelude::Fail::Py(
                    "CancelledError",
                    _
                ))
            );
            let (intent, result_status) = if cancel_order
                == GraphCancelOrder::CancelCommittedBeforeReturn
                && cancelled_by_graph
                && invocation.saver.is_ok()
            {
                (
                    TerminalIntent::Cancelled,
                    QuantumInvocationStatus::Cancelled,
                )
            } else {
                (
                    TerminalIntent::OutcomeUnknown {
                        reason: "cancellation_outcome_unproven".into(),
                    },
                    QuantumInvocationStatus::OutcomeUnknown {
                        reason: "cancellation_outcome_unproven".into(),
                    },
                )
            };
            let run = close_terminal(store, TerminalAuthority::Cancelling(cancel), intent).await?;
            let _ = status.send(result_status.clone());
            Ok(match result_status {
                QuantumInvocationStatus::Cancelled => QuantumInvocationResult::Cancelled { run },
                QuantumInvocationStatus::OutcomeUnknown { reason } => {
                    QuantumInvocationResult::OutcomeUnknown { run, reason }
                }
                _ => unreachable!(),
            })
        }
        OwnerAuthority::Running(dispatch) => {
            let QuantumSaverInvocation { graph, saver } = invocation;
            let Ok(saver) = saver else {
                let reason = "saver_quiescence_unproven".to_owned();
                let run = close_terminal(
                    store,
                    TerminalAuthority::Running(dispatch),
                    TerminalIntent::OutcomeUnknown {
                        reason: reason.clone(),
                    },
                )
                .await?;
                let _ = status.send(QuantumInvocationStatus::OutcomeUnknown {
                    reason: reason.clone(),
                });
                return Ok(QuantumInvocationResult::OutcomeUnknown { run, reason });
            };
            let outcome = match graph {
                Ok(()) => DurableGraphOutcome::Completed,
                Err(quantum_agent_harness::prelude::Fail::Interrupt(_)) => {
                    DurableGraphOutcome::Interrupted
                }
                Err(_) => DurableGraphOutcome::Failed,
            };
            let dispatch = match commit_graph_stop(store, dispatch, outcome).await? {
                ObservationCommitResolution::Recorded(dispatch) => dispatch,
                ObservationCommitResolution::CancelRequested(cancel) => {
                    let run = close_terminal(
                        store,
                        TerminalAuthority::Cancelling(cancel),
                        TerminalIntent::OutcomeUnknown {
                            reason: "event_budget_after_graph_return".into(),
                        },
                    )
                    .await?;
                    let reason = "event_budget_after_graph_return".to_owned();
                    let _ = status.send(QuantumInvocationStatus::OutcomeUnknown {
                        reason: reason.clone(),
                    });
                    return Ok(QuantumInvocationResult::OutcomeUnknown { run, reason });
                }
                ObservationCommitResolution::Absent(_) => {
                    panic!("graph stop remained absent after exact retry")
                }
            };
            let sealed = seal_invocation(store, saver, dispatch, outcome).await?;
            let (authority, checkpoint) = match sealed {
                SealedQuantumInvocation::Checkpointed(attested) => {
                    let (dispatch, checkpoint) = attested.into_parts();
                    (TerminalAuthority::Running(dispatch), Some(checkpoint))
                }
                SealedQuantumInvocation::NoCheckpoint(dispatch) => {
                    (TerminalAuthority::Running(dispatch), None)
                }
            };
            let (intent, result_status) = match (outcome, checkpoint.as_ref()) {
                (DurableGraphOutcome::Completed, Some(_)) => (
                    TerminalIntent::Completed,
                    QuantumInvocationStatus::Completed,
                ),
                (DurableGraphOutcome::Interrupted, Some(checkpoint)) => (
                    TerminalIntent::Paused(Box::new(checkpoint.receipt().clone())),
                    QuantumInvocationStatus::Paused,
                ),
                (DurableGraphOutcome::Failed, _) => (
                    TerminalIntent::Failed {
                        code: "graph_failed".into(),
                    },
                    QuantumInvocationStatus::Failed {
                        code: "graph_failed".into(),
                    },
                ),
                _ => (
                    TerminalIntent::OutcomeUnknown {
                        reason: "current_root_checkpoint_missing".into(),
                    },
                    QuantumInvocationStatus::OutcomeUnknown {
                        reason: "current_root_checkpoint_missing".into(),
                    },
                ),
            };
            let receipt = checkpoint.map(|checkpoint| checkpoint.receipt().clone());
            let run = close_terminal(store, authority, intent).await?;
            let _ = status.send(result_status.clone());
            Ok(match result_status {
                QuantumInvocationStatus::Completed => QuantumInvocationResult::Completed { run },
                QuantumInvocationStatus::Paused => QuantumInvocationResult::Paused {
                    run,
                    checkpoint: Box::new(receipt.expect("paused seal has checkpoint")),
                },
                QuantumInvocationStatus::Failed { code } => {
                    QuantumInvocationResult::Failed { run, code }
                }
                QuantumInvocationStatus::OutcomeUnknown { reason } => {
                    QuantumInvocationResult::OutcomeUnknown { run, reason }
                }
                _ => unreachable!(),
            })
        }
    }
}

struct GraphOwnerInvocation {
    store: WorkStore,
    dispatch: crate::work_store::DispatchedAttempt,
    active: crate::work_store::ActiveQuantumSaver,
    graph: Arc<Graph>,
    input: Input,
    opts: RunOpts,
    control: Arc<RunControl>,
    status: watch::Sender<QuantumInvocationStatus>,
    commands: mpsc::Receiver<InvocationCommand>,
}

async fn run_graph_owner(
    invocation: GraphOwnerInvocation,
) -> Result<QuantumInvocationResult, QuantumInvocationError> {
    let GraphOwnerInvocation {
        store,
        dispatch,
        active,
        graph,
        input,
        opts,
        control,
        status,
        mut commands,
    } = invocation;
    let (projection_tx, mut projections) = mpsc::channel(PROJECTION_QUEUE_CAPACITY);
    let gate = Arc::new(ProjectionGate::new());
    let order = Arc::new(AsyncMutex::new(GraphCancelOrder::Running));
    let sink_gate = gate.clone();
    let runner_order = order.clone();
    let mut runner = tokio::spawn(async move {
        let invocation = active
            .invoke_compiled(graph, input, opts, move |event| {
                for projected in project_event(event) {
                    sink_gate.send(&projection_tx, projected);
                }
            })
            .await;
        let mut order = runner_order.lock().await;
        if *order == GraphCancelOrder::Running {
            *order = GraphCancelOrder::ReturnedBeforeCancel;
        }
        invocation
    });
    let _abort_runner_on_drop = AbortOnDrop(runner.abort_handle());
    let mut authority = Some(OwnerAuthority::Running(dispatch));
    let mut durable_cancel_reason = None;
    let invocation = loop {
        tokio::select! {
            result = &mut runner => {
                match result {
                    Ok(invocation) => break invocation,
                    Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
                    Err(_) => panic!("graph runner task was aborted"),
                }
            }
            Some(projected) = projections.recv(), if matches!(authority, Some(OwnerAuthority::Running(_))) => {
                let mut cancel_order = order.lock().await;
                let current = authority.take().ok_or(QuantumInvocationError::DurableState)?;
                let OwnerAuthority::Running(dispatch) = current else { unreachable!() };
                let (next, projection_cancel_reason) = match commit_projection_with_persistence_cancel(&store, dispatch, projected).await {
                    Ok(next) => next,
                    Err(_) => {
                        drop(cancel_order);
                        gate.close();
                        stop_runner_and_fail(
                            &mut runner,
                            &control,
                            crate::work_store::CancelReason::EventPersistenceFailed.as_str(),
                        )
                        .await;
                    }
                };
                if let OwnerAuthority::Running(dispatch) = &next {
                    let _ = status.send(QuantumInvocationStatus::Running {
                        durable_event_sequence: dispatch.last_event_sequence(),
                    });
                } else {
                    if *cancel_order == GraphCancelOrder::Running {
                        *cancel_order = GraphCancelOrder::CancelCommittedBeforeReturn;
                    }
                    signal_durable_cancel(
                        &control,
                        &mut durable_cancel_reason,
                        projection_cancel_reason.expect("cancelling projection has a durable reason"),
                    );
                    drop(cancel_order);
                    let _ = status.send(QuantumInvocationStatus::Cancelling);
                }
                authority = Some(next);
            }
            Some(InvocationCommand::Cancel) = commands.recv() => {
                gate.close();
                let mut cancel_order = order.lock().await;
                while let Ok(projected) = projections.try_recv() {
                    let current = authority.take().ok_or(QuantumInvocationError::DurableState)?;
                    let OwnerAuthority::Running(dispatch) = current else {
                        authority = Some(current);
                        break;
                    };
                    let (next, projection_cancel_reason) = match commit_projection_with_persistence_cancel(&store, dispatch, projected).await {
                        Ok(next) => next,
                        Err(_) => {
                            drop(cancel_order);
                            stop_runner_and_fail(
                                &mut runner,
                                &control,
                                crate::work_store::CancelReason::EventPersistenceFailed.as_str(),
                            )
                            .await;
                        }
                    };
                    if matches!(next, OwnerAuthority::Cancelling(_)) {
                        signal_durable_cancel(
                            &control,
                            &mut durable_cancel_reason,
                            projection_cancel_reason.expect("cancelling projection has a durable reason"),
                        );
                        if *cancel_order == GraphCancelOrder::Running {
                            *cancel_order = GraphCancelOrder::CancelCommittedBeforeReturn;
                        }
                        let _ = status.send(QuantumInvocationStatus::Cancelling);
                    }
                    authority = Some(next);
                }
                let current = authority.take().ok_or(QuantumInvocationError::DurableState)?;
                let was_running = matches!(&current, OwnerAuthority::Running(_));
                authority = Some(match request_cancel(
                    &store,
                    current,
                    crate::work_store::CancelReason::Operator,
                ).await {
                    Ok(authority) => authority,
                    Err(_) => {
                        drop(cancel_order);
                        stop_runner_and_fail(
                            &mut runner,
                            &control,
                            crate::work_store::CancelReason::EventPersistenceFailed.as_str(),
                        )
                        .await;
                    }
                });
                if was_running {
                    signal_durable_cancel(
                        &control,
                        &mut durable_cancel_reason,
                        crate::work_store::CancelReason::Operator,
                    );
                    if *cancel_order == GraphCancelOrder::Running {
                        *cancel_order = GraphCancelOrder::CancelCommittedBeforeReturn;
                    }
                }
                drop(cancel_order);
                let _ = status.send(QuantumInvocationStatus::Cancelling);
            }
            () = gate.failure_notify.notified(), if gate.failure.load(Ordering::Acquire) != 0 => {
                gate.close();
                if gate.failure.load(Ordering::Acquire) == 2 {
                    stop_runner_and_fail(
                        &mut runner,
                        &control,
                        "projection_receiver_closed",
                    )
                    .await;
                }
                let mut cancel_order = order.lock().await;
                while let Ok(projected) = projections.try_recv() {
                    let current = authority.take().ok_or(QuantumInvocationError::DurableState)?;
                    let OwnerAuthority::Running(dispatch) = current else {
                        authority = Some(current);
                        break;
                    };
                    let (next, projection_cancel_reason) = match commit_projection_with_persistence_cancel(&store, dispatch, projected).await {
                        Ok(next) => next,
                        Err(_) => {
                            drop(cancel_order);
                            stop_runner_and_fail(
                                &mut runner,
                                &control,
                                crate::work_store::CancelReason::EventPersistenceFailed.as_str(),
                            )
                            .await;
                        }
                    };
                    if matches!(next, OwnerAuthority::Cancelling(_)) {
                        signal_durable_cancel(
                            &control,
                            &mut durable_cancel_reason,
                            projection_cancel_reason.expect("cancelling projection has a durable reason"),
                        );
                        if *cancel_order == GraphCancelOrder::Running {
                            *cancel_order = GraphCancelOrder::CancelCommittedBeforeReturn;
                        }
                        let _ = status.send(QuantumInvocationStatus::Cancelling);
                    }
                    authority = Some(next);
                }
                let current = authority.take().ok_or(QuantumInvocationError::DurableState)?;
                let reason = crate::work_store::CancelReason::ObservationQueueSaturated;
                let was_running = matches!(&current, OwnerAuthority::Running(_));
                authority = Some(match request_cancel(&store, current, reason).await {
                    Ok(authority) => authority,
                    Err(_) => {
                        drop(cancel_order);
                        stop_runner_and_fail(
                            &mut runner,
                            &control,
                            crate::work_store::CancelReason::EventPersistenceFailed.as_str(),
                        )
                        .await;
                    }
                });
                if was_running {
                    signal_durable_cancel(&control, &mut durable_cancel_reason, reason);
                    if *cancel_order == GraphCancelOrder::Running {
                        *cancel_order = GraphCancelOrder::CancelCommittedBeforeReturn;
                    }
                }
                drop(cancel_order);
                let _ = status.send(QuantumInvocationStatus::Cancelling);
            }
        }
    };
    gate.close();
    if let Some(reason) =
        drain_post_return_projections(&store, &mut authority, &mut projections).await?
    {
        signal_durable_cancel(&control, &mut durable_cancel_reason, reason);
        let _ = status.send(QuantumInvocationStatus::Cancelling);
    }
    reconcile_post_return_cancel(
        &store,
        &mut authority,
        &order,
        gate.failure.load(Ordering::Acquire),
        &mut commands,
        &status,
    )
    .await?;
    let authority = authority.ok_or(QuantumInvocationError::DurableState)?;
    debug_assert_eq!(
        durable_cancel_reason.map(crate::work_store::CancelReason::as_str),
        control.cancel_reason().as_deref()
    );
    let cancel_order = *order.lock().await;
    finish_graph_invocation(&store, authority, invocation, cancel_order, status).await
}

async fn drain_post_return_projections(
    store: &WorkStore,
    authority: &mut Option<OwnerAuthority>,
    projections: &mut mpsc::Receiver<ProjectedEvent>,
) -> Result<Option<crate::work_store::CancelReason>, QuantumInvocationError> {
    while let Ok(projected) = projections.try_recv() {
        let current = authority
            .take()
            .ok_or(QuantumInvocationError::DurableState)?;
        let OwnerAuthority::Running(dispatch) = current else {
            *authority = Some(current);
            return Ok(None);
        };
        let (next, reason) =
            commit_projection_with_persistence_cancel(store, dispatch, projected).await?;
        *authority = Some(next);
        if reason.is_some() {
            return Ok(reason);
        }
    }
    Ok(None)
}

async fn reconcile_post_return_cancel(
    store: &WorkStore,
    authority: &mut Option<OwnerAuthority>,
    order: &AsyncMutex<GraphCancelOrder>,
    projection_failure: u8,
    commands: &mut mpsc::Receiver<InvocationCommand>,
    status: &watch::Sender<QuantumInvocationStatus>,
) -> Result<(), QuantumInvocationError> {
    if projection_failure == 2 {
        panic!("projection receiver closed before graph return reconciliation");
    }
    if !matches!(authority, Some(OwnerAuthority::Running(_))) {
        return Ok(());
    }
    let reason = if projection_failure == 1 {
        Some(crate::work_store::CancelReason::ObservationQueueSaturated)
    } else if commands.try_recv().is_ok() {
        Some(crate::work_store::CancelReason::Operator)
    } else {
        None
    };
    let Some(reason) = reason else {
        return Ok(());
    };

    let cancel_order = order.lock().await;
    let current = authority
        .take()
        .ok_or(QuantumInvocationError::DurableState)?;
    *authority = Some(request_cancel(store, current, reason).await?);
    debug_assert_eq!(*cancel_order, GraphCancelOrder::ReturnedBeforeCancel);
    drop(cancel_order);
    let _ = status.send(QuantumInvocationStatus::Cancelling);
    Ok(())
}

const MAX_TOOL_TEXT_BYTES: usize = 4 * 1024;
const MAX_QUESTION_BYTES: usize = 2 * 1024;

pub(crate) type ProjectedEvent = DurableQuantumObservation;

fn bound_observation(observation: &mut DurableQuantumObservation) {
    if observation.encoded_len() <= crate::work_store::MAX_OBSERVATION_BYTES {
        return;
    }
    match observation {
        DurableQuantumObservation::AssistantText { truncated, .. }
        | DurableQuantumObservation::ToolLifecycle { truncated, .. }
        | DurableQuantumObservation::Subagent { truncated, .. } => *truncated = true,
        _ => return,
    }
    let mut excess = observation
        .encoded_len()
        .saturating_sub(crate::work_store::MAX_OBSERVATION_BYTES);
    match observation {
        DurableQuantumObservation::AssistantText { text, .. } => {
            trim_encoded_text(text, &mut excess);
        }
        DurableQuantumObservation::ToolLifecycle {
            text: Some(text), ..
        } => {
            trim_encoded_text(text, &mut excess);
        }
        DurableQuantumObservation::Subagent {
            text, tool_args, ..
        } => {
            if let Some(text) = text {
                trim_encoded_text(text, &mut excess);
            }
            if let Some(args) = tool_args {
                trim_encoded_text(args, &mut excess);
            }
        }
        _ => {}
    }
}

/// Remove only the suffix needed to fit the JSON-escaped byte budget.
fn trim_encoded_text(text: &mut String, excess: &mut usize) {
    if *excess == 0 {
        return;
    }
    let mut end = text.len();
    for (offset, character) in text.char_indices().rev() {
        let bytes = match character {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            '\0'..='\u{1f}' => 6,
            other => other.len_utf8(),
        };
        end = offset;
        *excess = excess.saturating_sub(bytes);
        if *excess == 0 {
            break;
        }
    }
    text.truncate(end);
}

fn bounded_text(text: String) -> (String, bool) {
    let (text, truncated) = bounded_bytes(text, MAX_ASSISTANT_TEXT_BYTES);
    let mut observation = DurableQuantumObservation::AssistantText { text, truncated };
    bound_observation(&mut observation);
    let DurableQuantumObservation::AssistantText { text, truncated } = observation else {
        unreachable!()
    };
    (text, truncated)
}

fn project_event(event: Event) -> Vec<ProjectedEvent> {
    match event {
        Event::Messages(message) => project_ai_message(&message.message)
            .map(|(text, truncated)| ProjectedEvent::AssistantText { text, truncated })
            .into_iter()
            .collect(),
        Event::Tools(tool) => {
            let Some(event) = tool.get("event").and_then(serde_json::Value::as_str) else {
                return Vec::new();
            };
            let phase = match event {
                "tool-started" => ToolPhase::Started,
                "tool-finished" => ToolPhase::Finished,
                "tool-error" => ToolPhase::Failed,
                _ => return Vec::new(),
            };
            let Some(call_id) = tool.get("tool_call_id").and_then(serde_json::Value::as_str) else {
                return Vec::new();
            };
            let tool_name = tool
                .get("tool_name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| {
                    !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
                })
                .map(str::to_owned);
            let (text, truncated) = tool_text(&tool, phase);
            vec![ProjectedEvent::ToolLifecycle {
                call_id_sha256: Sha256Digest::of_bytes(call_id.as_bytes()),
                tool_name,
                phase,
                text,
                truncated,
            }]
        }
        Event::Interrupt(interrupts) => vec![project_interrupt(&interrupts)],
        Event::Custom(value) => project_custom(value.as_ref()),
        Event::Sub { event, .. } => project_event(*event),
        Event::Updates { .. }
        | Event::Values { .. }
        | Event::Checkpoint(_)
        | Event::Task(_)
        | Event::TaskResult(_) => Vec::new(),
    }
}

fn bounded_bytes(mut text: String, limit: usize) -> (String, bool) {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = end != text.len();
    text.truncate(end);
    (text, truncated)
}

fn bounded_str(text: &str, limit: usize) -> (String, bool) {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), end != text.len())
}

fn tool_text(tool: &Value, phase: ToolPhase) -> (Option<String>, bool) {
    let raw = match phase {
        ToolPhase::Started => tool.get("input"),
        ToolPhase::Finished => tool.get("output"),
        ToolPhase::Failed => tool.get("message").or_else(|| tool.get("error")),
    };
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return (None, false);
    };
    let text = match raw {
        Value::String(text) => text.clone(),
        Value::Object(object) => object
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| raw.to_string()),
        other => other.to_string(),
    };
    if text.is_empty() {
        return (None, false);
    }
    let (text, truncated) = bounded_bytes(text, MAX_TOOL_TEXT_BYTES);
    (Some(text), truncated)
}

fn clip(value: Option<&str>, max: usize) -> String {
    value.unwrap_or("").chars().take(max).collect()
}

fn project_interrupt(interrupts: &[Arc<Value>]) -> ProjectedEvent {
    let pause = interrupts
        .iter()
        .find_map(|interrupt| project_time_window(interrupt));
    ProjectedEvent::Interrupted {
        count: u32::try_from(interrupts.len()).unwrap_or(u32::MAX),
        questions: interrupts
            .iter()
            .filter_map(|interrupt| project_question(interrupt))
            .collect(),
        pause_code: pause.as_ref().map(|pause| pause.0.clone()),
        pause_detail: pause.map(|pause| pause.1),
    }
}

fn project_time_window(interrupt: &Value) -> Option<(String, String)> {
    let payload = interrupt.get("value").unwrap_or(interrupt);
    if payload.get("kind").and_then(Value::as_str) != Some("decepticon.time_window") {
        return None;
    }
    let code = clip(payload.get("code").and_then(Value::as_str), 64);
    let detail = bounded_bytes(
        payload
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        512,
    )
    .0;
    if code.is_empty() && detail.is_empty() {
        return None;
    }
    Some((code, detail))
}

fn project_question(interrupt: &Value) -> Option<DurableQuestion> {
    let payload = interrupt.get("value").unwrap_or(interrupt);
    if payload.get("type").and_then(Value::as_str) != Some("ask_user_question") {
        return None;
    }
    let question = payload.get("question").and_then(Value::as_str)?;
    if question.is_empty() {
        return None;
    }
    Some(DurableQuestion {
        id: clip(payload.get("id").and_then(Value::as_str), 128),
        question: bounded_bytes(question.to_owned(), MAX_QUESTION_BYTES).0,
        header: clip(payload.get("header").and_then(Value::as_str), 60),
        options: payload
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(6)
            .filter_map(|option| {
                Some(DurableQuestionOption {
                    label: clip(Some(option.get("label")?.as_str()?), 200),
                    description: clip(option.get("description").and_then(Value::as_str), 200),
                })
            })
            .collect(),
        multi_select: payload
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_other: payload
            .get("allow_other")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

fn redact_subagent_args(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, nested)| {
                    let secret = matches!(
                        key.to_ascii_lowercase().as_str(),
                        "password"
                            | "passwd"
                            | "secret"
                            | "token"
                            | "api_key"
                            | "apikey"
                            | "private_key"
                            | "auth"
                            | "authorization"
                            | "credentials"
                            | "session"
                            | "cookie"
                    );
                    (
                        key.clone(),
                        if secret {
                            json!("***REDACTED***")
                        } else {
                            redact_subagent_args(nested)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_subagent_args).collect()),
        other => other.clone(),
    }
}

fn project_subagent(kind: &str, value: &Value) -> Option<ProjectedEvent> {
    if !matches!(
        kind,
        "subagent_start"
            | "subagent_message"
            | "subagent_tool_call"
            | "subagent_tool_result"
            | "subagent_end"
    ) {
        return None;
    }
    let (agent, agent_truncated) = bounded_str(
        value.get("agent").and_then(Value::as_str).unwrap_or(""),
        128,
    );
    if agent.is_empty() || agent.chars().any(char::is_control) {
        return None;
    }
    let raw_text = match kind {
        "subagent_start" => value.get("prompt").and_then(Value::as_str),
        "subagent_message" => value.get("text").and_then(Value::as_str),
        "subagent_tool_result" => value.get("content").and_then(Value::as_str),
        _ => None,
    }
    .unwrap_or("");
    let (text, mut truncated) = if raw_text.is_empty() {
        (None, false)
    } else {
        let (text, truncated) = bounded_str(raw_text, MAX_ASSISTANT_TEXT_BYTES);
        (Some(text), truncated)
    };
    truncated |= agent_truncated;
    let tool_name = value
        .get("tool")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control))
        .map(str::to_owned);
    let tool_args = value.get("args").map(|args| {
        let (args, args_truncated) =
            bounded_bytes(redact_subagent_args(args).to_string(), MAX_TOOL_TEXT_BYTES);
        truncated |= args_truncated;
        args
    });
    let status = match kind {
        "subagent_end" => Some(
            if value.get("error").and_then(Value::as_bool).unwrap_or(false)
                || value
                    .get("cancelled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                "error".into()
            } else {
                "success".into()
            },
        ),
        "subagent_tool_result" => Some(
            if value.get("status").and_then(Value::as_str) == Some("error") {
                "error".into()
            } else {
                "success".into()
            },
        ),
        _ => None,
    };
    let text = if kind == "subagent_end" {
        Some(match value.get("elapsed").and_then(Value::as_f64) {
            Some(elapsed) if elapsed.is_finite() && elapsed >= 0.0 => {
                format!("Completed ({}s)", elapsed.floor() as u64)
            }
            _ => "Completed".into(),
        })
        .or(text)
    } else {
        text
    };
    let mut observation = ProjectedEvent::Subagent {
        event: kind.to_owned(),
        agent,
        text,
        tool_name,
        tool_args,
        status,
        truncated,
    };
    bound_observation(&mut observation);
    Some(observation)
}

fn project_custom(value: &Value) -> Vec<ProjectedEvent> {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    if let Some(event) = project_subagent(kind, value) {
        return vec![event];
    }
    if !matches!(kind, "budget_usage" | "budget_warning" | "budget_exceeded") {
        return Vec::new();
    }
    let number = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
    };
    let (Some(spent), Some(cap), Some(pct)) =
        (number("spent_usd"), number("cap_usd"), number("used_pct"))
    else {
        return Vec::new();
    };
    vec![ProjectedEvent::Budget {
        kind: kind.to_owned(),
        spent_usd: spent.to_string(),
        cap_usd: cap.to_string(),
        used_pct: pct.to_string(),
    }]
}

fn project_ai_message(message: &serde_json::Value) -> Option<(String, bool)> {
    if !messages::is_ai(message)
        || message
            .get("type")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind.ends_with("Chunk"))
    {
        return None;
    }
    let text = match message.get("content") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                serde_json::Value::String(text) => Some(text.as_str()),
                serde_json::Value::Object(object)
                    if object.get("type").and_then(serde_json::Value::as_str) == Some("text") =>
                {
                    object.get("text").and_then(serde_json::Value::as_str)
                }
                _ => None,
            })
            .collect(),
        _ => String::new(),
    };
    (!text.is_empty()).then(|| bounded_text(text))
}

#[cfg(test)]
mod tests {
    use super::{
        AUTHORITY_RETRY_LIMIT, AbortOnDrop, GraphCancelOrder, InvocationCommand,
        MAX_ASSISTANT_TEXT_BYTES, OwnerAuthority, ProjectedEvent, ProjectionGate,
        QuantumInvocationError, QuantumInvocationOperation, QuantumInvocationRequest,
        QuantumInvocationResult, QuantumInvocationStatus, QuantumInvoker,
        commit_projection_with_persistence_cancel, drain_post_return_projections,
        finish_graph_invocation, project_ai_message, project_event, reconcile_post_return_cancel,
        request_cancel, stop_runner_and_fail,
    };
    use crate::work_store::{QuantumRunId, RunRequestId};
    use quantum_agent_harness::{
        prelude::{CompileOpts, NodeCtx, NodeOut, Reducer, START, StateGraph, node_fn},
        quantum_agent::pregel::Event,
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct FixedRuntime {
        key: crate::sandbox::work_runtime::WorkRuntimeKey,
        graph: Arc<quantum_agent_harness::prelude::Graph>,
        resolves: Arc<AtomicUsize>,
        authorization_barrier: Option<Arc<tokio::sync::Barrier>>,
    }

    impl super::QuantumRuntimeBackend for FixedRuntime {
        fn authorize<'a>(
            &'a self,
            _work_id: &'a crate::work_store::WorkId,
            _intent_id: &'a str,
        ) -> futures::future::BoxFuture<
            'a,
            Result<crate::sandbox::work_runtime::WorkRuntimeKey, QuantumInvocationError>,
        > {
            Box::pin(async {
                if let Some(barrier) = &self.authorization_barrier {
                    barrier.wait().await;
                }
                Ok(self.key.clone())
            })
        }

        fn resolve<'a>(
            &'a self,
            _pin: &'a crate::work_store::StoredGraphPin,
            _expected: &'a crate::sandbox::work_runtime::WorkRuntimeKey,
            _work_id: &'a crate::work_store::WorkId,
            _intent_id: &'a str,
        ) -> futures::future::BoxFuture<
            'a,
            Result<
                (
                    crate::sandbox::work_runtime::WorkRuntimeKey,
                    Arc<quantum_agent_harness::prelude::Graph>,
                ),
                QuantumInvocationError,
            >,
        > {
            self.resolves.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok((self.key.clone(), self.graph.clone())) })
        }
    }

    fn fixed_runtime(
        authorization: &crate::work_store::BoundSandboxAuthorization,
        graph: Arc<quantum_agent_harness::prelude::Graph>,
        resolves: Arc<AtomicUsize>,
    ) -> Arc<FixedRuntime> {
        Arc::new(FixedRuntime {
            key: crate::sandbox::work_runtime::WorkRuntimeKey {
                work_id: authorization.intent.work_id.clone(),
                intent_id: authorization.intent.id.clone(),
                binding_digest: authorization.binding.binding_digest.clone(),
                runtime_generation: authorization.binding.runtime_generation.clone(),
            },
            graph,
            resolves,
            authorization_barrier: None,
        })
    }

    fn interrupting_graph(nested: bool) -> Arc<quantum_agent_harness::prelude::Graph> {
        let mut child = StateGraph::new([("answer", Reducer::Last)]);
        child
            .add_node(
                "pause",
                node_fn(|_, context: NodeCtx| async move {
                    let answer = context.interrupt(json!({"kind": "operator_review"}))?;
                    Ok(NodeOut::Value(json!({"answer": *answer})))
                }),
            )
            .unwrap();
        child.add_edge(START, "pause").unwrap();
        let child = Arc::new(child.compile(CompileOpts::default()).unwrap());
        if !nested {
            return child;
        }

        let subgraph = child.clone();
        let mut parent = StateGraph::new([("answer", Reducer::Last)]);
        parent
            .add_node(
                "delegate",
                node_fn(move |_, context: NodeCtx| {
                    let subgraph = subgraph.clone();
                    async move {
                        let result = context.invoke_subgraph(&subgraph, json!({})).await?;
                        Ok(NodeOut::Value(json!({"answer": result["answer"]})))
                    }
                }),
            )
            .unwrap();
        parent.add_edge(START, "delegate").unwrap();
        Arc::new(parent.compile(CompileOpts::default()).unwrap())
    }

    #[test]
    fn projection_keeps_tool_text_and_drops_unrelated_canaries() {
        let canary = "TOP-SECRET-CANARY";
        let events = [
            Event::Interrupt(vec![json!({"private": canary}).into()]),
            Event::Sub {
                ns: vec!["worker".into()],
                event: Box::new(Event::Tools(Box::new(json!({
                    "event": "tool-started",
                    "tool_call_id": "call-7",
                    "tool_name": "lookup",
                    "input": canary,
                    "output": canary,
                    "error": canary,
                    "delta": canary,
                })))),
            },
            Event::Custom(json!({"custom": canary}).into()),
        ];
        let projected = events
            .into_iter()
            .flat_map(project_event)
            .collect::<Vec<_>>();

        assert!(matches!(
            projected.as_slice(),
            [
                ProjectedEvent::Interrupted { count: 1, questions, .. },
                ProjectedEvent::ToolLifecycle {
                    tool_name: Some(tool_name),
                    text: Some(text),
                    ..
                }
            ] if tool_name == "lookup" && text == canary && questions.is_empty()
        ));
        let encoded = serde_json::to_string(&format!("{projected:?}")).unwrap();
        assert!(!encoded.contains("\"private\""));
        assert!(!encoded.contains("\"custom\""));
    }

    #[test]
    fn projection_keeps_question_and_budget_content() {
        let question = project_event(Event::Interrupt(vec![
            json!({
                "type": "ask_user_question",
                "id": "ask-1",
                "question": "Choose the engagement mode",
                "header": "Mode",
                "options": [{"label": "Internal", "description": "Internal only"}],
                "multi_select": false,
                "allow_other": true
            })
            .into(),
        ]));
        assert!(matches!(
            question.as_slice(),
            [ProjectedEvent::Interrupted { questions, .. }]
                if questions[0].question == "Choose the engagement mode"
        ));
        let budget = project_event(Event::Custom(
            json!({
                "type": "budget_usage",
                "spent_usd": 0.35,
                "cap_usd": 0.5,
                "used_pct": 70.0
            })
            .into(),
        ));
        assert!(matches!(
            budget.as_slice(),
            [ProjectedEvent::Budget { kind, used_pct, .. }]
                if kind == "budget_usage" && used_pct == "70"
        ));
    }

    #[test]
    fn projection_keeps_subagent_and_time_window_content() {
        let message = project_event(Event::Sub {
            ns: vec!["recon".into()],
            event: Box::new(Event::Custom(
                json!({
                    "type": "subagent_message",
                    "agent": "recon",
                    "text": "Recon specialist reply",
                    "session_id": "abc123"
                })
                .into(),
            )),
        });
        assert!(matches!(
            message.as_slice(),
            [ProjectedEvent::Subagent { event, agent, text, .. }]
                if event == "subagent_message"
                    && agent == "recon"
                    && text.as_deref() == Some("Recon specialist reply")
        ));
        let tool = project_event(Event::Custom(
            json!({
                "type": "subagent_tool_call",
                "agent": "recon",
                "tool": "read_file",
                "args": {"path": "scope.txt", "password": "secret"}
            })
            .into(),
        ));
        assert!(matches!(
            tool.as_slice(),
            [ProjectedEvent::Subagent { tool_args: Some(args), tool_name: Some(name), .. }]
                if name == "read_file"
                    && args.contains("scope.txt")
                    && args.contains("***REDACTED***")
                    && !args.contains("secret")
        ));
        let pause = project_event(Event::Interrupt(vec![
            json!({
                "kind": "decepticon.time_window",
                "code": "BLACKOUT_WINDOW",
                "detail": "falls inside blackout window",
                "workspace_path": "/secret/workspace"
            })
            .into(),
        ]));
        assert!(matches!(
            pause.as_slice(),
            [ProjectedEvent::Interrupted {
                questions,
                pause_code: Some(code),
                pause_detail: Some(detail),
                ..
            }] if questions.is_empty()
                && code == "BLACKOUT_WINDOW"
                && detail == "falls inside blackout window"
        ));
        let encoded = serde_json::to_string(&format!("{pause:?}")).unwrap();
        assert!(!encoded.contains("/secret/workspace"));
    }

    #[test]
    fn projection_drops_invalid_tool_names_without_dropping_lifecycle() {
        let projected = project_event(Event::Tools(Box::new(json!({
            "event": "tool-started",
            "tool_call_id": "call-control",
            "tool_name": "unsafe\nname",
            "input": "TOP-SECRET-CANARY",
        }))));
        assert!(matches!(
            projected.as_slice(),
            [ProjectedEvent::ToolLifecycle {
                tool_name: None,
                phase: crate::work_store::ToolPhase::Started,
                ..
            }]
        ));
        assert!(matches!(
            projected.as_slice(),
            [ProjectedEvent::ToolLifecycle {
                text: Some(text),
                ..
            }] if text == "TOP-SECRET-CANARY"
        ));
    }

    #[test]
    fn projection_gate_linearizes_a_racing_send_before_close() {
        let gate = Arc::new(ProjectionGate::new());
        let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
        let send_entered = Arc::new(std::sync::Barrier::new(2));
        let release_send = Arc::new(std::sync::Barrier::new(2));
        let send_gate = gate.clone();
        let entered = send_entered.clone();
        let release = release_send.clone();
        let send = std::thread::spawn(move || {
            send_gate.send_after_check(
                &sender,
                ProjectedEvent::Interrupted {
                    count: 1,
                    questions: Vec::new(),
                    pause_code: None,
                    pause_detail: None,
                },
                || {
                    entered.wait();
                    release.wait();
                },
            );
        });
        send_entered.wait();
        let close_gate = gate.clone();
        let close = std::thread::spawn(move || close_gate.close());
        release_send.wait();
        send.join().unwrap();
        close.join().unwrap();

        assert_eq!(
            receiver.try_recv().unwrap(),
            ProjectedEvent::Interrupted {
                count: 1,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            }
        );
        let (late_sender, mut late_receiver) = tokio::sync::mpsc::channel(1);
        gate.send(
            &late_sender,
            ProjectedEvent::Interrupted {
                count: 2,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            },
        );
        assert!(late_receiver.try_recv().is_err());
    }

    #[test]
    fn message_projection_keeps_only_complete_ai_text_shapes() {
        assert_eq!(
            project_ai_message(&json!({"type": "ai", "content": "complete"})),
            Some(("complete".into(), false))
        );
        assert_eq!(
            project_ai_message(&json!({
                "type": "ai",
                "content": [
                    {"type": "text", "text": "safe"},
                    {"type": "image", "text": "TOP-SECRET-CANARY"},
                    {"type": "tool_call", "text": "TOP-SECRET-CANARY"}
                ],
                "tool_calls": [{"args": "TOP-SECRET-CANARY"}]
            })),
            Some(("safe".into(), false))
        );
        assert_eq!(
            project_ai_message(&json!({
                "type": "AIMessageChunk",
                "content": "TOP-SECRET-CANARY"
            })),
            None
        );
    }

    #[test]
    fn message_projection_bounds_the_exact_escaped_durable_envelope() {
        for adversarial in ['\n', '\0'] {
            let original = adversarial.to_string().repeat(MAX_ASSISTANT_TEXT_BYTES);
            let Some((projected, truncated)) = project_ai_message(&json!({
                "type": "ai",
                "content": original,
            })) else {
                panic!("complete AI text was dropped")
            };
            assert!(truncated);
            assert!(!projected.is_empty());
            assert!(projected.chars().all(|character| character == adversarial));
            let envelope = crate::evidence_chain::canonical_json(&json!({
                "kind": "assistant_text",
                "body": {"text": projected, "truncated": truncated},
            }))
            .unwrap();
            assert!(
                envelope.len() <= crate::work_store::MAX_OBSERVATION_BYTES,
                "escaped durable envelope exceeded its store bound"
            );
        }
    }

    #[tokio::test]
    async fn adversarial_escaped_text_commits_through_the_real_observation_boundary() {
        for adversarial in ['\n', '\0'] {
            let fixture = crate::work_store::quantum_run_fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let claim = match fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &crate::work_store::RunRequestId::new(),
                    crate::work_store::ClaimOperation::Start,
                    &crate::work_store::ProcessInstanceId::new(),
                    &crate::work_store::Sha256Digest::of_bytes(b"escaped-text"),
                )
                .await
                .unwrap()
            {
                crate::work_store::ClaimDecision::Claimed(claim) => claim,
                other => panic!("expected fresh claim, got {other:?}"),
            };
            let mut pending = claim.into_pending_dispatch();
            let dispatch = fixture
                .store
                .commit_quantum_dispatch(&mut pending)
                .await
                .unwrap();
            let (text, truncated) = project_ai_message(&json!({
                "type": "ai",
                "content": adversarial.to_string().repeat(MAX_ASSISTANT_TEXT_BYTES),
            }))
            .unwrap();
            assert!(matches!(
                super::commit_projection(
                    &fixture.store,
                    dispatch,
                    ProjectedEvent::AssistantText { text, truncated },
                )
                .await
                .unwrap(),
                OwnerAuthority::Running(_)
            ));
        }
    }

    #[tokio::test]
    async fn delegated_observations_bound_complete_envelopes_and_retain_authority() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = match fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &RunRequestId::new(),
                crate::work_store::ClaimOperation::Start,
                &crate::work_store::ProcessInstanceId::new(),
                &crate::work_store::Sha256Digest::of_bytes(b"delegated-envelopes"),
            )
            .await
            .unwrap()
        {
            crate::work_store::ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected claim, got {other:?}"),
        };
        let mut pending = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending)
            .await
            .unwrap();
        let mut authority = OwnerAuthority::Running(dispatch);

        for text in ["\0".repeat(16 * 1024), "\"\\\n界".repeat(4096)] {
            for kind in ["subagent_start", "subagent_message", "subagent_tool_result"] {
                let mut value = json!({
                    "type": kind,
                    "agent": "界".repeat(128),
                    "tool": "delegate",
                    "args": {"password": "DELEGATED-SECRET", "z_payload": "\u{1}".repeat(4096)},
                    "status": "error",
                    "unrelated": "UNRELATED-CANARY",
                });
                let field = match kind {
                    "subagent_start" => "prompt",
                    "subagent_message" => "text",
                    _ => "content",
                };
                value[field] = json!(text);
                let projected = project_event(Event::Custom(value.into())).pop().unwrap();
                assert!(projected.encoded_len() <= crate::work_store::MAX_OBSERVATION_BYTES);
                let ProjectedEvent::Subagent {
                    text: Some(kept),
                    tool_args: Some(args),
                    agent: kept_agent,
                    truncated: true,
                    ..
                } = &projected
                else {
                    panic!("delegated text and args were not marked truncated")
                };
                assert!(text.starts_with(kept.as_str()));
                assert!(!kept.is_empty());
                assert!(kept_agent.len() <= 128);
                assert!(args.contains("***REDACTED***"));
                assert!(!args.contains("DELEGATED-SECRET"));
                let OwnerAuthority::Running(dispatch) = authority else {
                    panic!("external observation unexpectedly cancelled the run")
                };
                authority = super::commit_projection(&fixture.store, dispatch, projected)
                    .await
                    .unwrap();
            }
        }

        let args_only = project_event(Event::Custom(
            json!({
                "type": "subagent_tool_call",
                "agent": "delegate",
                "tool": "synthetic",
                "args": {"password": "DELEGATED-SECRET", "z_payload": "界".repeat(4096)}
            })
            .into(),
        ))
        .pop()
        .unwrap();
        assert!(matches!(
            &args_only,
            ProjectedEvent::Subagent {
                text: None,
                truncated: true,
                ..
            }
        ));
        let OwnerAuthority::Running(dispatch) = authority else {
            panic!("lost running authority")
        };
        authority = super::commit_projection(&fixture.store, dispatch, args_only)
            .await
            .unwrap();

        // Malformed metadata and oversized non-text observations do not consume
        // authority or mutate the ledger; the following good event still commits.
        for malformed in [
            ProjectedEvent::Subagent {
                event: "subagent_message".into(),
                agent: "\n".into(),
                text: Some("bad metadata".into()),
                tool_name: None,
                tool_args: None,
                status: None,
                truncated: false,
            },
            ProjectedEvent::Interrupted {
                count: 1,
                questions: vec![],
                pause_code: None,
                pause_detail: Some("x".repeat(crate::work_store::MAX_OBSERVATION_BYTES)),
            },
        ] {
            let before = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
            let OwnerAuthority::Running(dispatch) = authority else {
                panic!("lost running authority")
            };
            authority = super::commit_projection(&fixture.store, dispatch, malformed)
                .await
                .unwrap();
            assert_eq!(
                fixture.store.quantum_run(&run.id).await.unwrap().unwrap(),
                before
            );
        }
        let OwnerAuthority::Running(dispatch) = authority else {
            panic!("lost running authority")
        };
        super::commit_projection(
            &fixture.store,
            dispatch,
            ProjectedEvent::AssistantText {
                text: "still available".into(),
                truncated: false,
            },
        )
        .await
        .unwrap();
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(32).unwrap())
            .await
            .unwrap();
        let observations = events
            .events
            .iter()
            .filter(|event| event.kind == crate::work_store::QuantumEventKind::Observation)
            .collect::<Vec<_>>();
        assert_eq!(observations.len(), 8);
        for event in observations {
            let encoded = crate::evidence_chain::canonical_json(&event.payload).unwrap();
            assert!(encoded.len() <= crate::work_store::MAX_OBSERVATION_BYTES);
            assert!(!encoded.contains("DELEGATED-SECRET"));
            assert!(!encoded.contains("UNRELATED-CANARY"));
            if event.payload["body"]["event"] == "subagent_tool_result" {
                assert_eq!(event.payload["body"]["status"], "error");
            }
        }
    }

    #[tokio::test]
    async fn invalid_operation_state_table_preserves_store_and_supervisor() {
        use crate::work_store::{
            ClaimDecision, ClaimOperation, ProcessInstanceId, QuantumRunState, Sha256Digest,
        };
        for state in [
            QuantumRunState::Ready,
            QuantumRunState::Paused,
            QuantumRunState::Retryable,
            QuantumRunState::Completed,
        ] {
            let fixture = crate::work_store::quantum_run_fixture().await;
            let initial = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let resolves = Arc::new(AtomicUsize::new(0));
            let runtime = fixed_runtime(
                &fixture.authorization,
                interrupting_graph(false),
                resolves.clone(),
            );
            let shutdown = crate::work_service::WorkServiceShutdown::new();
            let signal = shutdown.subscribe();
            let invoker = QuantumInvoker::new(
                fixture.store.clone(),
                ProcessInstanceId::new(),
                runtime,
                shutdown,
            )
            .unwrap();
            if state == QuantumRunState::Retryable {
                let ClaimDecision::Claimed(claim) = fixture
                    .store
                    .claim_quantum_attempt(
                        &initial.id,
                        initial.revision,
                        &RunRequestId::new(),
                        ClaimOperation::Start,
                        &ProcessInstanceId::new(),
                        &Sha256Digest::of_bytes(b"pre-dispatch"),
                    )
                    .await
                    .unwrap()
                else {
                    panic!("expected claim")
                };
                fixture
                    .store
                    .fail_quantum_before_dispatch(&claim, "graph_resolution_failed")
                    .await
                    .unwrap();
            } else if state != QuantumRunState::Ready {
                let result = invoker
                    .invoke(QuantumInvocationRequest {
                        run_id: initial.id.clone(),
                        expected_revision: initial.revision,
                        request_id: RunRequestId::new(),
                        operation: QuantumInvocationOperation::Start { input: json!({}) },
                    })
                    .unwrap()
                    .wait()
                    .await
                    .unwrap();
                let QuantumInvocationResult::Paused { run, .. } = result else {
                    panic!("expected pause")
                };
                if state == QuantumRunState::Completed {
                    invoker
                        .invoke(QuantumInvocationRequest {
                            run_id: run.id,
                            expected_revision: run.revision,
                            request_id: RunRequestId::new(),
                            operation: QuantumInvocationOperation::Resume {
                                value: json!("yes"),
                            },
                        })
                        .unwrap()
                        .wait()
                        .await
                        .unwrap();
                }
            }
            let before = fixture
                .store
                .quantum_run(&initial.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(before.state, state);
            let dispatches = resolves.load(Ordering::SeqCst);
            let operations = [
                QuantumInvocationOperation::Start { input: json!({}) },
                QuantumInvocationOperation::Retry { input: json!({}) },
                QuantumInvocationOperation::Resume {
                    value: json!("yes"),
                },
            ];
            for operation in operations {
                if matches!(
                    (&operation, state),
                    (
                        QuantumInvocationOperation::Start { .. },
                        QuantumRunState::Ready
                    ) | (
                        QuantumInvocationOperation::Retry { .. },
                        QuantumRunState::Retryable
                    ) | (
                        QuantumInvocationOperation::Resume { .. },
                        QuantumRunState::Paused
                    )
                ) {
                    continue;
                }
                assert_eq!(
                    invoker
                        .invoke(QuantumInvocationRequest {
                            run_id: before.id.clone(),
                            expected_revision: before.revision,
                            request_id: RunRequestId::new(),
                            operation,
                        })
                        .unwrap()
                        .wait()
                        .await,
                    Err(QuantumInvocationError::InvalidOperation),
                );
                assert_eq!(
                    fixture
                        .store
                        .quantum_run(&before.id)
                        .await
                        .unwrap()
                        .unwrap(),
                    before
                );
                assert_eq!(resolves.load(Ordering::SeqCst), dispatches);
                assert!(signal.borrow().is_none());
            }
            assert_eq!(
                invoker
                    .invoke(QuantumInvocationRequest {
                        run_id: before.id.clone(),
                        expected_revision: before.revision + 1,
                        request_id: RunRequestId::new(),
                        operation: QuantumInvocationOperation::Start { input: json!({}) },
                    })
                    .unwrap()
                    .wait()
                    .await,
                Err(QuantumInvocationError::StaleRevision),
            );
            assert_eq!(
                fixture
                    .store
                    .quantum_run(&before.id)
                    .await
                    .unwrap()
                    .unwrap(),
                before
            );
            if state != QuantumRunState::Completed {
                let operation = match state {
                    QuantumRunState::Ready => {
                        QuantumInvocationOperation::Start { input: json!({}) }
                    }
                    QuantumRunState::Retryable => {
                        QuantumInvocationOperation::Retry { input: json!({}) }
                    }
                    _ => QuantumInvocationOperation::Resume {
                        value: json!("yes"),
                    },
                };
                assert!(
                    invoker
                        .invoke(QuantumInvocationRequest {
                            run_id: before.id.clone(),
                            expected_revision: before.revision,
                            request_id: RunRequestId::new(),
                            operation,
                        })
                        .unwrap()
                        .wait()
                        .await
                        .is_ok()
                );
                assert_eq!(resolves.load(Ordering::SeqCst), dispatches + 1);
            }
            assert!(signal.borrow().is_none());
            assert!(!invoker.inner.unavailable.load(Ordering::Acquire));
        }
    }

    #[tokio::test]
    async fn competing_owner_rejections_preserve_live_attempt_and_cancellation() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut graph = StateGraph::new([("answer", Reducer::Last)]);
        let node_entered = entered.clone();
        let node_release = release.clone();
        graph
            .add_node(
                "hold",
                node_fn(move |_, _: NodeCtx| {
                    let entered = node_entered.clone();
                    let release = node_release.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(NodeOut::Value(json!({"answer": "cancelled"})))
                    }
                }),
            )
            .unwrap();
        graph.add_edge(START, "hold").unwrap();
        let resolves = Arc::new(AtomicUsize::new(0));
        let runtime = fixed_runtime(
            &fixture.authorization,
            Arc::new(graph.compile(CompileOpts::default()).unwrap()),
            resolves.clone(),
        );
        let shutdown = crate::work_service::WorkServiceShutdown::new();
        let signal = shutdown.subscribe();
        let owner = QuantumInvoker::new(
            fixture.store.clone(),
            crate::work_store::ProcessInstanceId::new(),
            runtime.clone(),
            shutdown.clone(),
        )
        .unwrap();
        let competitor = QuantumInvoker::new(
            fixture.store.clone(),
            crate::work_store::ProcessInstanceId::new(),
            runtime,
            shutdown,
        )
        .unwrap();
        let request = QuantumInvocationRequest {
            run_id: run.id.clone(),
            expected_revision: run.revision,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start { input: json!({}) },
        };
        let mut live = owner.invoke(request.clone()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let before = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
        for contender in [
            request.clone(),
            QuantumInvocationRequest {
                request_id: RunRequestId::new(),
                expected_revision: before.revision,
                ..request.clone()
            },
        ] {
            assert_eq!(
                competitor.invoke(contender).unwrap().wait().await,
                Err(QuantumInvocationError::ActiveRun),
            );
            assert_eq!(
                fixture.store.quantum_run(&run.id).await.unwrap().unwrap(),
                before
            );
            assert!(signal.borrow().is_none());
        }
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        live.request_cancel().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while live.status() != QuantumInvocationStatus::Cancelling {
                live.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        release.notify_one();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(5), live.wait())
                .await
                .unwrap(),
            Ok(QuantumInvocationResult::Cancelled { .. }
                | QuantumInvocationResult::OutcomeUnknown { .. })
        ));
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(32).unwrap())
            .await
            .unwrap();
        assert_eq!(
            events
                .events
                .iter()
                .filter(|event| {
                    event.kind == crate::work_store::QuantumEventKind::CancelRequested
                })
                .count(),
            1
        );
        assert!(signal.borrow().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn racing_preclaim_revision_rejection_does_not_stop_either_invoker() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let resolves = Arc::new(AtomicUsize::new(0));
        let mut runtime = fixed_runtime(
            &fixture.authorization,
            interrupting_graph(false),
            resolves.clone(),
        );
        Arc::get_mut(&mut runtime).unwrap().authorization_barrier =
            Some(Arc::new(tokio::sync::Barrier::new(2)));
        let shutdown = crate::work_service::WorkServiceShutdown::new();
        let signal = shutdown.subscribe();
        let first = QuantumInvoker::new(
            fixture.store.clone(),
            crate::work_store::ProcessInstanceId::new(),
            runtime.clone(),
            shutdown.clone(),
        )
        .unwrap();
        let second = QuantumInvoker::new(
            fixture.store.clone(),
            crate::work_store::ProcessInstanceId::new(),
            runtime,
            shutdown,
        )
        .unwrap();
        let request = QuantumInvocationRequest {
            run_id: run.id.clone(),
            expected_revision: run.revision,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start { input: json!({}) },
        };
        let one = first.invoke(request.clone()).unwrap();
        let two = second
            .invoke(QuantumInvocationRequest {
                request_id: RunRequestId::new(),
                ..request
            })
            .unwrap();
        let (one, two) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(one.wait(), two.wait())
        })
        .await
        .unwrap();
        assert!(
            matches!(
                (&one, &two),
                (
                    Ok(QuantumInvocationResult::Paused { .. }),
                    Err(QuantumInvocationError::StaleRevision)
                ) | (
                    Err(QuantumInvocationError::StaleRevision),
                    Ok(QuantumInvocationResult::Paused { .. })
                )
            ),
            "{one:?}, {two:?}"
        );
        assert_eq!(resolves.load(Ordering::SeqCst), 1);
        assert!(signal.borrow().is_none());
        for invoker in [first, second] {
            let paused = fixture.store.quantum_run(&run.id).await.unwrap().unwrap();
            assert_eq!(
                invoker
                    .invoke(QuantumInvocationRequest {
                        run_id: run.id.clone(),
                        expected_revision: paused.revision,
                        request_id: RunRequestId::new(),
                        operation: QuantumInvocationOperation::Start { input: json!({}) },
                    })
                    .unwrap()
                    .wait()
                    .await,
                Err(QuantumInvocationError::InvalidOperation),
            );
            assert_eq!(
                fixture.store.quantum_run(&run.id).await.unwrap().unwrap(),
                paused
            );
            assert!(invoker.shutdown_signal().borrow().is_none());
        }
    }

    #[tokio::test]
    async fn actual_store_read_failure_still_shuts_down_the_supervisor() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let runtime = fixed_runtime(
            &fixture.authorization,
            interrupting_graph(false),
            Arc::new(AtomicUsize::new(0)),
        );
        let invoker = QuantumInvoker::new(
            fixture.store.clone(),
            crate::work_store::ProcessInstanceId::new(),
            runtime,
            crate::work_service::WorkServiceShutdown::new(),
        )
        .unwrap();
        let signal = invoker.shutdown_signal();
        let connection =
            rusqlite::Connection::open(fixture._home.path().join("state/engagements/index.sqlite"))
                .unwrap();
        connection
            .execute_batch("ALTER TABLE quantum_runs RENAME TO unavailable_quantum_runs")
            .unwrap();
        let result = invoker
            .invoke(QuantumInvocationRequest {
                run_id: run.id,
                expected_revision: run.revision,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            })
            .unwrap()
            .wait()
            .await;
        assert_eq!(result, Err(QuantumInvocationError::InvokerUnavailable));
        assert_eq!(
            *signal.borrow(),
            Some(crate::work_service::WorkServiceShutdownReason::QuantumOwnerFailed),
        );
    }

    #[tokio::test]
    async fn post_return_saturation_and_queued_cancel_close_outcome_unknown() {
        for (projection_failure, queue_cancel, expected_reason) in [
            (1, false, "observation_queue_saturated"),
            (0, true, "operator"),
        ] {
            let fixture = crate::work_store::quantum_run_fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let claim = match fixture
                .store
                .claim_quantum_attempt(
                    &run.id,
                    run.revision,
                    &crate::work_store::RunRequestId::new(),
                    crate::work_store::ClaimOperation::Start,
                    &crate::work_store::ProcessInstanceId::new(),
                    &crate::work_store::Sha256Digest::of_bytes(expected_reason.as_bytes()),
                )
                .await
                .unwrap()
            {
                crate::work_store::ClaimDecision::Claimed(claim) => claim,
                other => panic!("expected fresh claim, got {other:?}"),
            };
            let mut pending = claim.into_pending_dispatch();
            let dispatch = fixture
                .store
                .commit_quantum_dispatch(&mut pending)
                .await
                .unwrap();
            let mut authority = Some(OwnerAuthority::Running(dispatch));
            let order = tokio::sync::Mutex::new(GraphCancelOrder::ReturnedBeforeCancel);
            let (commands, mut command_rx) = tokio::sync::mpsc::channel(1);
            if queue_cancel {
                commands.send(InvocationCommand::Cancel).await.unwrap();
            }
            let (status, _) = tokio::sync::watch::channel(QuantumInvocationStatus::Running {
                durable_event_sequence: 2,
            });

            reconcile_post_return_cancel(
                &fixture.store,
                &mut authority,
                &order,
                projection_failure,
                &mut command_rx,
                &status,
            )
            .await
            .unwrap();
            assert!(matches!(authority, Some(OwnerAuthority::Cancelling(_))));
            assert_eq!(*order.lock().await, GraphCancelOrder::ReturnedBeforeCancel);

            let result = finish_graph_invocation(
                &fixture.store,
                authority.unwrap(),
                crate::work_store::QuantumSaverInvocation {
                    graph: Ok(()),
                    saver: Err(crate::work_store::WorkStoreError::InvalidStoredState(
                        "unused after a returned-before-cancel cutpoint".into(),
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
                .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(16).unwrap())
                .await
                .unwrap();
            let cancel = events
                .events
                .iter()
                .find(|event| event.kind == crate::work_store::QuantumEventKind::CancelRequested)
                .expect("post-return cancel was not committed");
            assert_eq!(
                cancel
                    .payload
                    .get("reason")
                    .and_then(serde_json::Value::as_str),
                Some(expected_reason)
            );
        }
    }

    #[tokio::test]
    async fn duplicate_post_return_cancel_preserves_first_reason_and_order() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = match fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &crate::work_store::RunRequestId::new(),
                crate::work_store::ClaimOperation::Start,
                &crate::work_store::ProcessInstanceId::new(),
                &crate::work_store::Sha256Digest::of_bytes(b"duplicate-cancel"),
            )
            .await
            .unwrap()
        {
            crate::work_store::ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected fresh claim, got {other:?}"),
        };
        let mut pending = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending)
            .await
            .unwrap();
        let mut authority = Some(
            request_cancel(
                &fixture.store,
                OwnerAuthority::Running(dispatch),
                crate::work_store::CancelReason::EventBudgetExhausted,
            )
            .await
            .unwrap(),
        );
        let order = tokio::sync::Mutex::new(GraphCancelOrder::CancelCommittedBeforeReturn);
        let (commands, mut command_rx) = tokio::sync::mpsc::channel(1);
        commands.send(InvocationCommand::Cancel).await.unwrap();
        let (status, _) = tokio::sync::watch::channel(QuantumInvocationStatus::Cancelling);

        reconcile_post_return_cancel(
            &fixture.store,
            &mut authority,
            &order,
            0,
            &mut command_rx,
            &status,
        )
        .await
        .unwrap();
        assert!(matches!(authority, Some(OwnerAuthority::Cancelling(_))));
        assert_eq!(
            *order.lock().await,
            GraphCancelOrder::CancelCommittedBeforeReturn
        );
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(16).unwrap())
            .await
            .unwrap();
        let cancels = events
            .events
            .iter()
            .filter(|event| event.kind == crate::work_store::QuantumEventKind::CancelRequested)
            .collect::<Vec<_>>();
        assert_eq!(cancels.len(), 1);
        assert_eq!(
            cancels[0]
                .payload
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("event_budget_exhausted")
        );
    }

    #[tokio::test]
    async fn public_invoke_survives_client_drop_and_attaches_only_exact_request_bytes() {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = starts.clone();
        let invoker = QuantumInvoker::new_for_test(Arc::new(move |_request| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        }));
        let request = QuantumInvocationRequest {
            run_id: QuantumRunId::new(),
            expected_revision: 7,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start {
                input: json!({"messages": ["same"]}),
            },
        };

        drop(invoker.invoke(request.clone()).unwrap());
        tokio::task::yield_now().await;
        let attached = invoker.invoke(request.clone()).unwrap();
        assert_eq!(attached.run_id(), &request.run_id);
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        let mut conflict = request;
        conflict.operation = QuantumInvocationOperation::Start {
            input: json!({"messages": ["different"]}),
        };
        assert!(matches!(
            invoker.invoke(conflict),
            Err(QuantumInvocationError::RequestConflict)
        ));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn durable_invoker_resumes_root_and_nested_interrupts_once() {
        for nested in [false, true] {
            let fixture = crate::work_store::quantum_run_fixture().await;
            let run = fixture
                .store
                .ensure_quantum_run(&fixture.authorization, &fixture.graph)
                .await
                .unwrap();
            let resolves = Arc::new(AtomicUsize::new(0));
            let runtime = Arc::new(FixedRuntime {
                key: crate::sandbox::work_runtime::WorkRuntimeKey {
                    work_id: fixture.authorization.intent.work_id.clone(),
                    intent_id: fixture.authorization.intent.id.clone(),
                    binding_digest: fixture.authorization.binding.binding_digest.clone(),
                    runtime_generation: fixture.authorization.binding.runtime_generation.clone(),
                },
                graph: interrupting_graph(nested),
                resolves: resolves.clone(),
                authorization_barrier: None,
            });
            let invoker = QuantumInvoker::new(
                fixture.store.clone(),
                crate::work_store::ProcessInstanceId::new(),
                runtime.clone(),
                crate::work_service::WorkServiceShutdown::new(),
            )
            .unwrap();
            let start = QuantumInvocationRequest {
                run_id: run.id.clone(),
                expected_revision: run.revision,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            };
            fixture
                .store
                .arm_quantum_ack_loss(crate::work_store::QuantumAckLoss::Terminal);
            let first = invoker.invoke(start.clone()).unwrap().wait().await.unwrap();
            let QuantumInvocationResult::Paused { run: paused, .. } = first else {
                panic!("durable invoker did not pause an interrupting graph")
            };

            let reopened = crate::work_store::WorkStore::open(fixture._home.path())
                .await
                .unwrap();
            let restarted = QuantumInvoker::new(
                reopened.clone(),
                crate::work_store::ProcessInstanceId::new(),
                runtime.clone(),
                crate::work_service::WorkServiceShutdown::new(),
            )
            .unwrap();
            let replay = restarted
                .invoke(start.clone())
                .unwrap()
                .wait()
                .await
                .unwrap();
            let QuantumInvocationResult::Paused { run: replayed, .. } = replay else {
                panic!("durable restart did not replay the paused result")
            };
            assert_eq!(replayed, paused);
            assert_eq!(resolves.load(Ordering::SeqCst), 1);

            let completed = restarted
                .invoke(QuantumInvocationRequest {
                    run_id: replayed.id.clone(),
                    expected_revision: replayed.revision,
                    request_id: RunRequestId::new(),
                    operation: QuantumInvocationOperation::Resume {
                        value: json!("approved"),
                    },
                })
                .unwrap()
                .wait()
                .await
                .unwrap();
            assert!(matches!(
                completed,
                QuantumInvocationResult::Completed { .. }
            ));
            assert_eq!(resolves.load(Ordering::SeqCst), 2);

            let fresh = QuantumInvoker::new(
                reopened.clone(),
                crate::work_store::ProcessInstanceId::new(),
                runtime,
                crate::work_service::WorkServiceShutdown::new(),
            )
            .unwrap();
            assert_eq!(
                fresh.invoke(start).unwrap().wait().await,
                Err(QuantumInvocationError::RequestConflict),
            );
            assert!(fresh.shutdown_signal().borrow().is_none());
            assert_eq!(resolves.load(Ordering::SeqCst), 2);

            let events = reopened
                .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(32).unwrap())
                .await
                .unwrap();
            assert_eq!(
                events
                    .events
                    .iter()
                    .filter(|event| {
                        event.kind == crate::work_store::QuantumEventKind::AttemptPaused
                    })
                    .count(),
                1
            );
            assert_eq!(
                events
                    .events
                    .iter()
                    .filter(|event| {
                        event.kind == crate::work_store::QuantumEventKind::AttemptCompleted
                    })
                    .count(),
                1
            );
            let outcomes = events
                .events
                .iter()
                .filter(|event| event.payload["kind"] == "graph_stopped")
                .map(|event| event.payload["body"]["outcome"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(outcomes, ["interrupted", "completed"]);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_releases_active_run_before_returning() {
        let invoker = QuantumInvoker::new_for_test(Arc::new(|_request| {
            Box::pin(async { Err(QuantumInvocationError::InvalidRequest) })
        }));
        for _ in 0..64 {
            let run_id = QuantumRunId::new();
            let first = QuantumInvocationRequest {
                run_id: run_id.clone(),
                expected_revision: 1,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            };
            assert!(matches!(
                invoker.invoke(first).unwrap().wait().await,
                Err(QuantumInvocationError::InvalidRequest)
            ));
            assert!(
                !invoker
                    .inner
                    .registry
                    .lock()
                    .unwrap()
                    .active
                    .contains_key(&run_id)
            );
            let follow_up = invoker.invoke(QuantumInvocationRequest {
                run_id,
                expected_revision: 1,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Resume {
                    value: json!("approved"),
                },
            });
            assert!(
                !matches!(follow_up, Err(QuantumInvocationError::ActiveRun)),
                "wait returned while the completed run was still active"
            );
            assert!(matches!(
                follow_up.unwrap().wait().await,
                Err(QuantumInvocationError::InvalidRequest)
            ));
        }
    }

    #[tokio::test]
    async fn owner_panic_and_abort_fire_shutdown_and_make_invoker_unavailable() {
        for abort in [false, true] {
            let invoker = QuantumInvoker::new_for_test(Arc::new(move |_request| {
                if abort {
                    Box::pin(std::future::pending())
                } else {
                    Box::pin(async { panic!("owner panic") })
                }
            }));
            let mut shutdown = invoker.shutdown_signal();
            let request = QuantumInvocationRequest {
                run_id: QuantumRunId::new(),
                expected_revision: 1,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start {
                    input: json!({"messages": ["hello"]}),
                },
            };
            let invocation = invoker.invoke(request.clone()).unwrap();
            if abort {
                invoker.abort_owner(&request.run_id, &request.request_id);
            }
            shutdown.changed().await.unwrap();
            assert_eq!(
                *shutdown.borrow(),
                Some(crate::work_service::WorkServiceShutdownReason::QuantumOwnerFailed)
            );
            assert!(matches!(
                invocation.wait().await,
                Err(QuantumInvocationError::InvokerUnavailable)
            ));
            assert!(matches!(
                invoker.invoke(QuantumInvocationRequest {
                    request_id: RunRequestId::new(),
                    ..request
                }),
                Err(QuantumInvocationError::InvokerUnavailable)
            ));
        }
    }

    #[tokio::test]
    async fn durable_owner_fatal_aborts_child_runner_and_stops_tool_effects() {
        let effects = Arc::new(AtomicUsize::new(0));
        let observed_abort = Arc::new(std::sync::Mutex::new(None));
        let owner_effects = effects.clone();
        let owner_abort = observed_abort.clone();
        let invoker = QuantumInvoker::new_for_test(Arc::new(move |_request| {
            let effects = owner_effects.clone();
            let observed_abort = owner_abort.clone();
            Box::pin(async move {
                let runner = tokio::spawn(async move {
                    loop {
                        effects.fetch_add(1, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                    }
                });
                let abort = runner.abort_handle();
                *observed_abort.lock().unwrap() = Some(abort.clone());
                let _abort_on_drop = AbortOnDrop(abort);
                tokio::task::yield_now().await;
                Err(QuantumInvocationError::DurableState)
            })
        }));
        let mut shutdown = invoker.shutdown_signal();
        let invocation = invoker
            .invoke(QuantumInvocationRequest {
                run_id: QuantumRunId::new(),
                expected_revision: 1,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            })
            .unwrap();

        shutdown.changed().await.unwrap();
        assert!(matches!(
            invocation.wait().await,
            Err(QuantumInvocationError::InvokerUnavailable)
        ));
        let abort = observed_abort.lock().unwrap().clone().unwrap();
        for _ in 0..100 {
            if abort.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(abort.is_finished(), "fatal child runner remained detached");
        let stopped_at = effects.load(Ordering::SeqCst);
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(effects.load(Ordering::SeqCst), stopped_at);
    }

    #[tokio::test]
    async fn bounded_precommit_observation_absence_commits_persistence_cancel() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = match fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &RunRequestId::new(),
                crate::work_store::ClaimOperation::Start,
                &crate::work_store::ProcessInstanceId::new(),
                &crate::work_store::Sha256Digest::of_bytes(b"bounded-absence"),
            )
            .await
            .unwrap()
        {
            crate::work_store::ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected fresh claim, got {other:?}"),
        };
        let mut pending = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending)
            .await
            .unwrap();
        for _ in 0..AUTHORITY_RETRY_LIMIT {
            fixture
                .store
                .arm_quantum_ack_loss(crate::work_store::QuantumAckLoss::ObservationPreCommit);
        }

        let (authority, reason) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            commit_projection_with_persistence_cancel(
                &fixture.store,
                dispatch,
                ProjectedEvent::Interrupted {
                    count: 1,
                    questions: Vec::new(),
                    pause_code: None,
                    pause_detail: None,
                },
            ),
        )
        .await
        .expect("persistent pre-commit absence exceeded the retry deadline")
        .unwrap();
        assert!(matches!(authority, OwnerAuthority::Cancelling(_)));
        assert_eq!(
            reason,
            Some(crate::work_store::CancelReason::EventPersistenceFailed)
        );
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(16).unwrap())
            .await
            .unwrap();
        let cancel = events
            .events
            .iter()
            .find(|event| event.kind == crate::work_store::QuantumEventKind::CancelRequested)
            .unwrap();
        assert_eq!(
            cancel
                .payload
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("event_persistence_failed")
        );
    }

    #[tokio::test]
    async fn post_return_projection_absence_commits_persistence_cancel() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let claim = match fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &RunRequestId::new(),
                crate::work_store::ClaimOperation::Start,
                &crate::work_store::ProcessInstanceId::new(),
                &crate::work_store::Sha256Digest::of_bytes(b"post-return-absence"),
            )
            .await
            .unwrap()
        {
            crate::work_store::ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected fresh claim, got {other:?}"),
        };
        let mut pending = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending)
            .await
            .unwrap();
        for _ in 0..AUTHORITY_RETRY_LIMIT {
            fixture
                .store
                .arm_quantum_ack_loss(crate::work_store::QuantumAckLoss::ObservationPreCommit);
        }
        let (projection_tx, mut projections) = tokio::sync::mpsc::channel(1);
        projection_tx
            .send(ProjectedEvent::Interrupted {
                count: 1,
                questions: Vec::new(),
                pause_code: None,
                pause_detail: None,
            })
            .await
            .unwrap();
        drop(projection_tx);
        let mut authority = Some(OwnerAuthority::Running(dispatch));

        let reason = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            drain_post_return_projections(&fixture.store, &mut authority, &mut projections),
        )
        .await
        .expect("post-return drain exceeded the retry deadline")
        .unwrap();

        assert_eq!(
            reason,
            Some(crate::work_store::CancelReason::EventPersistenceFailed)
        );
        assert!(matches!(authority, Some(OwnerAuthority::Cancelling(_))));
        let events = fixture
            .store
            .quantum_run_events(&run.id, 0, std::num::NonZeroU16::new(16).unwrap())
            .await
            .unwrap();
        let cancel = events
            .events
            .iter()
            .find(|event| event.kind == crate::work_store::QuantumEventKind::CancelRequested)
            .expect("post-return persistence cancel was not committed");
        assert_eq!(
            cancel
                .payload
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("event_persistence_failed")
        );
    }

    #[tokio::test]
    async fn process_registry_retains_the_owner_supervisor_handle() {
        let invoker =
            QuantumInvoker::new_for_test(Arc::new(|_request| Box::pin(std::future::pending())));
        let request = QuantumInvocationRequest {
            run_id: QuantumRunId::new(),
            expected_revision: 1,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start {
                input: json!({"messages": ["hello"]}),
            },
        };
        drop(invoker.invoke(request.clone()).unwrap());
        let registry = invoker.inner.registry.lock().unwrap();
        let entry = registry
            .entries
            .get(&(request.run_id, request.request_id))
            .unwrap();
        let supervisor = entry.supervisor.lock().unwrap();
        assert!(
            supervisor
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
        );
    }

    #[tokio::test]
    async fn completed_registry_retention_is_bounded_and_keeps_recent_exact_attach() {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = starts.clone();
        let invoker = QuantumInvoker::new_for_test(Arc::new(move |_request| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(QuantumInvocationError::InvalidRequest) })
        }));
        let mut recent = None;
        for _ in 0..300 {
            let request = QuantumInvocationRequest {
                run_id: QuantumRunId::new(),
                expected_revision: 1,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            };
            recent = Some(request.clone());
            assert!(matches!(
                invoker.invoke(request).unwrap().wait().await,
                Err(QuantumInvocationError::InvalidRequest)
            ));
        }
        assert!(
            invoker.inner.registry.lock().unwrap().entries.len()
                <= super::COMPLETED_INVOCATION_RETENTION
        );
        let starts_before_attach = starts.load(Ordering::SeqCst);
        drop(invoker.invoke(recent.unwrap()).unwrap());
        tokio::task::yield_now().await;
        assert_eq!(starts.load(Ordering::SeqCst), starts_before_attach);
    }

    #[tokio::test]
    async fn evicted_exact_request_replays_durable_terminal_without_graph_dispatch() {
        let fixture = crate::work_store::quantum_run_fixture().await;
        let run = fixture
            .store
            .ensure_quantum_run(&fixture.authorization, &fixture.graph)
            .await
            .unwrap();
        let request = QuantumInvocationRequest {
            run_id: run.id.clone(),
            expected_revision: run.revision,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start {
                input: json!({"messages": ["durable replay"]}),
            },
        };
        let request_digest = request.digest().unwrap();
        let claim = match fixture
            .store
            .claim_quantum_attempt(
                &run.id,
                run.revision,
                &request.request_id,
                crate::work_store::ClaimOperation::Start,
                &crate::work_store::ProcessInstanceId::new(),
                &request_digest,
            )
            .await
            .unwrap()
        {
            crate::work_store::ClaimDecision::Claimed(claim) => claim,
            other => panic!("expected claim, got {other:?}"),
        };
        let mut pending_dispatch = claim.into_pending_dispatch();
        let dispatch = fixture
            .store
            .commit_quantum_dispatch(&mut pending_dispatch)
            .await
            .unwrap();
        let mut terminal = crate::work_store::TerminalAuthority::Running(dispatch)
            .prepare_terminal(crate::work_store::TerminalIntent::Completed)
            .unwrap();
        fixture
            .store
            .commit_quantum_terminal(&mut terminal)
            .await
            .unwrap();
        assert!(matches!(
            terminal.finish().unwrap(),
            crate::work_store::TerminalCommitResolution::Closed(_)
        ));

        let graph_dispatches = Arc::new(AtomicUsize::new(0));
        let target_run = run.id.clone();
        let store = fixture.store.clone();
        let counted = graph_dispatches.clone();
        let invoker = QuantumInvoker::new_for_test(Arc::new(move |request| {
            if request.run_id != target_run {
                return Box::pin(async { Err(QuantumInvocationError::InvalidRequest) });
            }
            let store = store.clone();
            let counted = counted.clone();
            Box::pin(async move {
                let run = store
                    .quantum_run(&request.run_id)
                    .await
                    .map_err(|_| QuantumInvocationError::DurableState)?
                    .ok_or(QuantumInvocationError::DurableState)?;
                let (status, _) =
                    tokio::sync::watch::channel(super::QuantumInvocationStatus::Preparing);
                if let Some(result) =
                    super::durable_request_replay(&store, &run, &request, &status).await?
                {
                    return Ok(result);
                }
                counted.fetch_add(1, Ordering::SeqCst);
                Err(QuantumInvocationError::DurableState)
            })
        }));

        assert!(matches!(
            invoker.invoke(request.clone()).unwrap().wait().await,
            Ok(super::QuantumInvocationResult::Completed { .. })
        ));
        for _ in 0..super::COMPLETED_INVOCATION_RETENTION {
            let filler = QuantumInvocationRequest {
                run_id: QuantumRunId::new(),
                expected_revision: 0,
                request_id: RunRequestId::new(),
                operation: QuantumInvocationOperation::Start { input: json!({}) },
            };
            assert!(matches!(
                invoker.invoke(filler).unwrap().wait().await,
                Err(QuantumInvocationError::InvalidRequest)
            ));
        }
        assert!(
            !invoker
                .inner
                .registry
                .lock()
                .unwrap()
                .entries
                .contains_key(&(request.run_id.clone(), request.request_id.clone()))
        );
        assert!(matches!(
            invoker.invoke(request).unwrap().wait().await,
            Ok(super::QuantumInvocationResult::Completed { .. })
        ));
        assert_eq!(graph_dispatches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn non_cooperative_runner_is_aborted_before_owner_fails() {
        let mut runner = tokio::spawn(std::future::pending::<()>());
        let control = quantum_agent_harness::quantum_agent::runtime::RunControl::default();
        let fatal = tokio::spawn(async move {
            stop_runner_and_fail(&mut runner, &control, "test_fatal_shutdown").await
        });
        let join = tokio::time::timeout(std::time::Duration::from_secs(1), fatal)
            .await
            .expect("fatal shutdown is bounded")
            .expect_err("fatal shutdown panics after runner abort");
        assert!(join.is_panic());
    }

    #[test]
    fn invoke_without_tokio_runtime_leaves_no_ghost_registry_owner() {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = starts.clone();
        let invoker = QuantumInvoker::new_for_test(Arc::new(move |_request| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        }));
        let request = QuantumInvocationRequest {
            run_id: QuantumRunId::new(),
            expected_revision: 1,
            request_id: RunRequestId::new(),
            operation: QuantumInvocationOperation::Start {
                input: json!({"messages": ["hello"]}),
            },
        };
        assert!(matches!(
            invoker.invoke(request.clone()),
            Err(QuantumInvocationError::InvokerUnavailable)
        ));

        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                drop(invoker.invoke(request).unwrap());
                tokio::task::yield_now().await;
            });
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }
}
