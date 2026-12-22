use std::{
    collections::HashMap,
    fmt,
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use futures::FutureExt;
use quantum_agent_harness::{prelude::messages, quantum_agent::pregel::Event};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::{
    evidence_chain,
    work_store::{
        QuantumCheckpointReceipt, QuantumRun, QuantumRunId, RunRequestId, Sha256Digest, ToolPhase,
    },
};

const MAX_ASSISTANT_TEXT_BYTES: usize = 16 * 1024;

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
        checkpoint: QuantumCheckpointReceipt,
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
    RuntimeAuthorization,
    DurableState,
    GraphResolution,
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
            Self::RuntimeAuthorization => "quantum runtime authorization is not live",
            Self::DurableState => "quantum durable state transition failed",
            Self::GraphResolution => "quantum graph resolution failed",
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
type TestOwner = dyn Fn(QuantumInvocationRequest) -> OwnerFuture + Send + Sync + 'static;

struct InvocationEntry {
    digest: Sha256Digest,
    status: watch::Receiver<QuantumInvocationStatus>,
    commands: mpsc::Sender<InvocationCommand>,
    completion: watch::Receiver<Option<Result<QuantumInvocationResult, QuantumInvocationError>>>,
}

#[derive(Default)]
struct InvocationRegistry {
    entries: HashMap<(QuantumRunId, RunRequestId), Arc<InvocationEntry>>,
    active: HashMap<QuantumRunId, (RunRequestId, Sha256Digest)>,
}

struct InvokerInner {
    registry: Mutex<InvocationRegistry>,
    unavailable: AtomicBool,
    owner: Arc<TestOwner>,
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
    fn digest(&self) -> Result<Sha256Digest, QuantumInvocationError> {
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
    #[cfg(test)]
    fn new_for_test(owner: Arc<TestOwner>) -> Self {
        Self {
            inner: Arc::new(InvokerInner {
                registry: Mutex::new(InvocationRegistry::default()),
                unavailable: AtomicBool::new(false),
                owner,
            }),
        }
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
        let (commands, _command_rx) = mpsc::channel(8);
        let (completion_tx, completion) = watch::channel(None);
        let entry = Arc::new(InvocationEntry {
            digest: digest.clone(),
            status,
            commands,
            completion,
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
        runtime.spawn(async move {
            let outcome = AssertUnwindSafe((owner)(owner_request))
                .catch_unwind()
                .await;
            let result = match outcome {
                Ok(result) => result,
                Err(_) => {
                    inner.unavailable.store(true, Ordering::Release);
                    let _ = status_tx.send(QuantumInvocationStatus::OutcomeUnknown {
                        reason: "owner_panicked".into(),
                    });
                    Err(QuantumInvocationError::InvokerUnavailable)
                }
            };
            let _ = completion_tx.send(Some(result));
            if let Ok(mut registry) = inner.registry.lock()
                && registry
                    .active
                    .get(&run_id)
                    .is_some_and(|(active_request, _)| active_request == &request_id)
            {
                registry.active.remove(&run_id);
            }
        });
        Ok(invocation_from_entry(request.run_id, &entry))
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

#[derive(Clone, Debug, Eq, PartialEq)]
enum ProjectedEvent {
    AssistantText {
        text: String,
        truncated: bool,
    },
    ToolLifecycle {
        call_id_sha256: Sha256Digest,
        tool_name: Option<String>,
        phase: ToolPhase,
    },
    Interrupted {
        count: u32,
    },
}

fn bounded_text(text: String) -> (String, bool) {
    if text.len() <= MAX_ASSISTANT_TEXT_BYTES {
        return (text, false);
    }
    let mut boundary = MAX_ASSISTANT_TEXT_BYTES;
    while !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    (text[..boundary].to_owned(), true)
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
                .filter(|name| !name.is_empty() && name.len() <= 128)
                .map(str::to_owned);
            vec![ProjectedEvent::ToolLifecycle {
                call_id_sha256: Sha256Digest::of_bytes(call_id.as_bytes()),
                tool_name,
                phase,
            }]
        }
        Event::Interrupt(interrupts) => vec![ProjectedEvent::Interrupted {
            count: u32::try_from(interrupts.len()).unwrap_or(u32::MAX),
        }],
        Event::Sub { event, .. } => project_event(*event),
        Event::Updates { .. }
        | Event::Values { .. }
        | Event::Checkpoint(_)
        | Event::Task(_)
        | Event::TaskResult(_)
        | Event::Custom(_) => Vec::new(),
    }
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
        ProjectedEvent, QuantumInvocationError, QuantumInvocationOperation,
        QuantumInvocationRequest, QuantumInvoker, project_ai_message, project_event,
    };
    use crate::work_store::{QuantumRunId, RunRequestId};
    use quantum_agent_harness::quantum_agent::pregel::Event;
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn projection_discards_raw_canaries_and_preserves_subgraph_fifo() {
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
                ProjectedEvent::Interrupted { count: 1, .. },
                ProjectedEvent::ToolLifecycle {
                    tool_name: Some(tool_name),
                    ..
                }
            ] if tool_name == "lookup"
        ));
        let encoded = serde_json::to_string(&format!("{projected:?}")).unwrap();
        assert!(!encoded.contains(canary));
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
            assert!(*shutdown.borrow());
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
    async fn process_registry_retains_the_owner_supervisor_handle() {
        let invoker = QuantumInvoker::new_for_test(Arc::new(|_request| {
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
        drop(invoker.invoke(request.clone()).unwrap());
        let registry = invoker.inner.registry.lock().unwrap();
        let entry = registry
            .entries
            .get(&(request.run_id, request.request_id))
            .unwrap();
        let supervisor = entry.supervisor.lock().unwrap();
        assert!(supervisor.as_ref().is_some_and(|handle| !handle.is_finished()));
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
