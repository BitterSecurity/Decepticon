use chrono::{Duration, Utc};
use decepticon_quantum_runtime::sandbox::admission::VerifiedRuntime;
use decepticon_quantum_runtime::sandbox::gateway::client_config;
use decepticon_quantum_runtime::sandbox::work_reconciliation::{
    ObservedSandbox, ObservedWorkspace, OpenShellWorkBoundary, ReconcileFailure, ReconcileOutcome,
    ReconcileRetryReason, WorkSandboxBoundary, WorkSandboxInventory, WorkSandboxTarget,
    openshell_reconciliation_runner, reconcile_once,
};
use decepticon_quantum_runtime::work_service::{
    ReconciliationRunner, SandboxAdmissionView, WorkExecutionRuntime, WorkRuntimeRegistry,
    WorkRuntimeView,
};
use decepticon_quantum_runtime::work_store::{
    ApprovalPreview, ExpectedTurn, PinnedSandboxImage, SandboxAttentionReason, SandboxBinding,
    SandboxBindingInput, SandboxReconciliationClaimOutcome, SandboxReconciliationState, ScopeDraft,
    StartExecution, WorkId, WorkStore, WorkStoreError,
};
use openshell_sdk::{DeleteOptions, OpenShellClient, raw};
use reqwest::StatusCode;
use sqlx::SqlitePool;
use std::collections::{HashMap, VecDeque};
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader, Write};
use std::net::Ipv4Addr;
#[cfg(target_os = "linux")]
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::Mutex;
use std::time::{Duration as StdDuration, Instant};
use tokio::task::JoinHandle;

const IMAGE: &str = "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HTTP_SECRET: [u8; 32] = [0x55; 32];

#[cfg(target_os = "linux")]
struct WorkServerProcess {
    child: Child,
    _stdout: BufReader<ChildStdout>,
    url: String,
}

#[cfg(target_os = "linux")]
struct QuantumModelRoute<'a> {
    base_url: &'a str,
    key_file: &'a std::path::Path,
    model: &'a str,
}

#[cfg(target_os = "linux")]
impl WorkServerProcess {
    fn start(home: &std::path::Path, endpoint: &str, image: Option<&str>) -> Result<Self, String> {
        Self::start_with_model(home, endpoint, image, None)
    }

    fn start_with_model(
        home: &std::path::Path,
        endpoint: &str,
        image: Option<&str>,
        model_route: Option<QuantumModelRoute<'_>>,
    ) -> Result<Self, String> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_work_server"));
        command
            .arg("--home")
            .arg(home)
            .arg("--port")
            .arg("0")
            .env("DECEPTICON_OPENSHELL_ENDPOINT", endpoint)
            .env_remove("DECEPTICON_OPENSHELL_IMAGE")
            .env_remove("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE")
            .env_remove("DECEPTICON_QUANTUM_MODEL_BASE_URL")
            .env_remove("DECEPTICON_QUANTUM_MODEL_KEY_FILE")
            .env_remove("DECEPTICON_FORCED_MODEL")
            .env_remove("DECEPTICON_DESKTOP_MODEL")
            .env_remove("DECEPTICON_QUANTUM_MODEL")
            .env_remove("DECEPTICON_BUDGET__ENGAGEMENT_USD")
            .env_remove("DECEPTICON_BUDGET__PER_AGENT_USD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(image) = image {
            command.env("DECEPTICON_OPENSHELL_IMAGE", image);
        }
        if let Some(model_route) = model_route {
            command
                .env("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "direct")
                .env("DECEPTICON_QUANTUM_MODEL_BASE_URL", model_route.base_url)
                .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", model_route.key_file)
                .env("DECEPTICON_QUANTUM_MODEL", model_route.model);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("start work_server: {error}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "work_server stdin unavailable".to_owned())?;
        stdin
            .write_all(&HTTP_SECRET)
            .map_err(|error| format!("write work_server secret: {error}"))?;
        drop(stdin);
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "work_server stdout unavailable".to_owned())?;
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        stdout
            .read_line(&mut line)
            .map_err(|error| format!("read work_server address: {error}"))?;
        let port = serde_json::from_str::<serde_json::Value>(&line)
            .map_err(|error| format!("parse work_server address {line:?}: {error}"))?
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port > 0)
            .ok_or_else(|| format!("work_server returned invalid address: {line:?}"))?;
        Ok(Self {
            child,
            _stdout: stdout,
            url: format!("http://127.0.0.1:{port}"),
        })
    }

    fn stop(mut self) -> Result<(), String> {
        self.child
            .kill()
            .map_err(|error| format!("stop work_server: {error}"))?;
        let status = self
            .child
            .wait()
            .map_err(|error| format!("wait for work_server: {error}"))?;
        if status.success() || status.code().is_none() {
            Ok(())
        } else {
            Err(format!("work_server stopped with {status}"))
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for WorkServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn serve_admission_http(
    store: WorkStore,
    execution: WorkExecutionRuntime,
) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind admission HTTP");
    let url = format!("http://{}", listener.local_addr().expect("HTTP address"));
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            decepticon_quantum_runtime::work_service::router_with_execution_runtime(
                store,
                HTTP_SECRET,
                execution,
            ),
        )
        .await
        .expect("serve admission HTTP");
    });
    (url, task)
}

fn exact_runtime_view(value: serde_json::Value) -> Result<WorkRuntimeView, String> {
    let mut keys = value
        .as_object()
        .ok_or_else(|| "runtime response is not an object".to_owned())?
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    if keys != ["binding_digest", "intent_id", "state", "work_id"] {
        return Err(format!(
            "runtime response exposed unexpected fields: {keys:?}"
        ));
    }
    serde_json::from_value(value).map_err(|error| format!("runtime response is invalid: {error}"))
}

fn scope() -> ScopeDraft {
    let now = Utc::now();
    ScopeDraft {
        client: "Synthetic client".into(),
        authorization_reference: "AUTH-RECONCILIATION-1".into(),
        start_date: (now - Duration::days(1)).date_naive().to_string(),
        end_date: (now + Duration::days(1)).date_naive().to_string(),
        testing_window: "UTC".into(),
        engagement_type: "external".into(),
        in_scope: vec!["example.test".into()],
        out_of_scope: vec![],
        authorized_windows: vec![[
            (now - Duration::hours(1)).to_rfc3339(),
            (now + Duration::hours(1)).to_rfc3339(),
        ]],
        prohibited_actions: vec![],
        permitted_actions: vec![],
    }
}

struct PendingWork {
    home: tempfile::TempDir,
    store: WorkStore,
    id: WorkId,
}

async fn pending_work() -> PendingWork {
    pending_work_with_image(IMAGE).await
}

async fn pending_work_with_image(sandbox_image: &str) -> PendingWork {
    let home = tempfile::tempdir().unwrap();
    let store = WorkStore::open(home.path()).await.unwrap();
    let work = store
        .create_from_first_message("create-reconciliation", "Assess example.test")
        .await
        .unwrap();
    store.provision(&work.id).await.unwrap();
    let turn = store
        .claim_intake_turn(&work.id, "test-model")
        .await
        .unwrap()
        .unwrap();
    store
        .complete_intake_turn(&turn, "Review the final scope")
        .await
        .unwrap();
    let candidate = store
        .propose_roe_draft(
            &work.id,
            &scope(),
            &ExpectedTurn {
                id: turn.id,
                sequence: turn.sequence,
            },
            None,
        )
        .await
        .unwrap();
    let approval = store
        .approve_roe(
            &work.id,
            &ApprovalPreview {
                candidate_id: candidate.id.clone(),
                candidate_version: candidate.version,
                turn_id: candidate.turn_id.clone(),
                turn_sequence: candidate.turn_sequence,
                document_sha256: candidate.document_sha256.clone(),
                policy_sha256: candidate.policy_sha256.clone(),
            },
            "00000000-0000-4000-8000-000000000061",
        )
        .await
        .unwrap();
    store
        .claim_execution_intent(
            &work.id,
            &StartExecution {
                client_request_id: "start-reconciliation-1".into(),
                expected_candidate_id: candidate.id,
                expected_candidate_version: candidate.version,
                expected_turn_id: candidate.turn_id,
                expected_turn_sequence: candidate.turn_sequence,
                expected_operator_action_id: approval.operator_action_id,
                expected_roe_sha256: candidate.document_sha256,
                expected_policy_sha256: candidate.policy_sha256,
            },
            &PinnedSandboxImage::parse(sandbox_image).unwrap(),
        )
        .await
        .unwrap();
    PendingWork {
        home,
        store,
        id: work.id,
    }
}

async fn claim(
    store: &WorkStore,
    id: &WorkId,
) -> decepticon_quantum_runtime::work_store::SandboxReconciliationClaim {
    match store.claim_sandbox_reconciliation(id).await.unwrap() {
        SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
        SandboxReconciliationClaimOutcome::Admitted(_) => panic!("unexpected admitted binding"),
    }
}

#[tokio::test]
async fn concurrent_and_restart_claims_keep_one_canonical_attempt_uuid() {
    let PendingWork {
        home,
        store: first,
        id,
    } = pending_work().await;
    let second = WorkStore::open(home.path()).await.unwrap();
    let (left, right) = tokio::join!(claim(&first, &id), claim(&second, &id));
    assert_eq!(left, right);
    assert_eq!(
        uuid::Uuid::parse_str(&left.attempt_id).unwrap().to_string(),
        left.attempt_id
    );

    drop(first);
    drop(second);
    let reopened = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(claim(&reopened, &id).await, left);
}

#[tokio::test]
async fn needs_attention_reason_is_stable_and_preserves_the_attempt() {
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let mut stale = claimed.clone();
    stale.attempt_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        store
            .mark_sandbox_needs_attention(&stale, SandboxAttentionReason::DuplicateSandbox)
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
    store
        .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::DuplicateSandbox)
        .await
        .unwrap();
    store
        .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::DuplicateSandbox)
        .await
        .unwrap();
    assert!(matches!(
        store
            .mark_sandbox_needs_attention(&claimed, SandboxAttentionReason::ImageMismatch)
            .await,
        Err(WorkStoreError::RequestConflict)
    ));
    let reconciliation = store.sandbox_reconciliation(&id).await.unwrap().unwrap();
    assert_eq!(
        reconciliation.state,
        SandboxReconciliationState::NeedsAttention
    );
    assert_eq!(reconciliation.attempt_token, claimed.attempt_id);
    assert_eq!(
        reconciliation.reason_code.as_deref(),
        Some("duplicate_sandbox")
    );
}

fn binding_input(
    claim: &decepticon_quantum_runtime::work_store::SandboxReconciliationClaim,
) -> SandboxBindingInput {
    let (workspace_name, sandbox_name) = claim.resource_names();
    SandboxBindingInput {
        workspace_id: "workspace-id".into(),
        workspace_name,
        sandbox_id: "sandbox-id".into(),
        sandbox_name,
        runtime_generation: "generation-1".into(),
        effective_policy_version: 1,
        effective_policy_sha256: "b".repeat(64),
        image_evidence: Some(claim.intent.sandbox_image.as_str().into()),
    }
}

#[tokio::test]
async fn immutable_binding_commit_replays_exactly_and_rejects_a_conflict() {
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let input = binding_input(&claimed);
    let committed = store
        .commit_sandbox_binding(&claimed, &input)
        .await
        .unwrap();
    assert_eq!(
        store.sandbox_binding(&id).await.unwrap(),
        Some(committed.clone())
    );
    assert_eq!(
        store
            .commit_sandbox_binding(&claimed, &input)
            .await
            .unwrap(),
        committed
    );
    assert_eq!(
        store.claim_sandbox_reconciliation(&id).await.unwrap(),
        SandboxReconciliationClaimOutcome::Admitted(committed)
    );

    let mut changed = input;
    changed.sandbox_id = "foreign-sandbox".into();
    assert!(matches!(
        store.commit_sandbox_binding(&claimed, &changed).await,
        Err(WorkStoreError::RequestConflict)
    ));
    assert_eq!(
        store
            .sandbox_binding(&id)
            .await
            .unwrap()
            .unwrap()
            .binding_digest
            .len(),
        52
    );
}

#[tokio::test]
async fn v6_legacy_hex_binding_is_preserved_by_v7_upgrade() {
    let PendingWork { home, store, id } = pending_work().await;
    let claimed = claim(&store, &id).await;
    drop(store);
    let database = home.path().join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    for statement in [
        "DROP TABLE quantum_observation_commits",
        "DROP TRIGGER quantum_saver_manifest_no_update",
        "DROP TRIGGER quantum_saver_manifest_no_delete",
        "DROP TRIGGER quantum_saver_entries_no_update",
        "DROP TRIGGER quantum_saver_entries_no_delete",
        "DROP TRIGGER quantum_saver_checkpoint_no_insert",
        "DROP TRIGGER quantum_saver_checkpoint_no_update",
        "DROP TRIGGER quantum_saver_checkpoint_no_delete",
        "DROP TRIGGER quantum_saver_writes_no_insert",
        "DROP TRIGGER quantum_saver_writes_no_update",
        "DROP TRIGGER quantum_saver_writes_no_delete",
        "DROP TABLE quantum_saver_manifest_entries",
        "DROP TABLE quantum_saver_manifests",
        "DROP TABLE writes",
        "DROP TABLE checkpoints",
        "DROP TABLE quantum_run_checkpoints",
        "DROP TABLE quantum_run_events",
        "DROP TABLE quantum_run_attempts",
        "DROP TABLE quantum_runs",
        "DROP INDEX sandbox_bindings_quantum_identity_idx",
        "DROP TRIGGER reconciliation_admitted_requires_binding_insert",
        "DROP TRIGGER reconciliation_admitted_requires_binding_update",
        "DROP TRIGGER reconciliation_binding_prevents_demotion",
        "DROP TRIGGER sandbox_bindings_admit_reconciliation",
        "DROP TRIGGER sandbox_bindings_no_update",
        "DROP TRIGGER sandbox_bindings_no_delete",
        "ALTER TABLE sandbox_bindings RENAME TO sandbox_bindings_v7_source",
        "CREATE TABLE sandbox_bindings (work_id TEXT PRIMARY KEY NOT NULL, intent_id TEXT NOT NULL UNIQUE, workspace_id TEXT NOT NULL, workspace_name TEXT NOT NULL, sandbox_id TEXT NOT NULL UNIQUE, sandbox_name TEXT NOT NULL, runtime_generation TEXT NOT NULL, effective_policy_version INTEGER NOT NULL CHECK (effective_policy_version > 0), effective_policy_sha256 TEXT NOT NULL CHECK (length(effective_policy_sha256) = 64 AND effective_policy_sha256 NOT GLOB '*[^0-9a-f]*'), image_evidence TEXT, binding_digest TEXT NOT NULL UNIQUE CHECK (length(binding_digest) = 64 AND binding_digest NOT GLOB '*[^0-9a-f]*'), admitted_at TEXT NOT NULL, UNIQUE(intent_id, work_id), FOREIGN KEY(intent_id, work_id) REFERENCES execution_intents(id, work_id) ON DELETE CASCADE, FOREIGN KEY(intent_id, work_id) REFERENCES sandbox_reconciliations(intent_id, work_id) ON DELETE CASCADE)",
        "DROP TABLE sandbox_bindings_v7_source",
        "CREATE TRIGGER reconciliation_admitted_requires_binding_insert BEFORE INSERT ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_admitted_requires_binding_update BEFORE UPDATE OF state ON sandbox_reconciliations WHEN NEW.state = 'admitted' AND NOT EXISTS (SELECT 1 FROM sandbox_bindings WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id) BEGIN SELECT RAISE(ABORT, 'admitted reconciliation requires binding'); END",
        "CREATE TRIGGER reconciliation_binding_prevents_demotion BEFORE UPDATE OF state ON sandbox_reconciliations WHEN OLD.state = 'admitted' AND NEW.state != 'admitted' BEGIN SELECT RAISE(ABORT, 'admitted reconciliation is final'); END",
        "CREATE TRIGGER sandbox_bindings_admit_reconciliation AFTER INSERT ON sandbox_bindings BEGIN UPDATE sandbox_reconciliations SET state = 'admitted', reason_code = NULL, updated_at = NEW.admitted_at WHERE intent_id = NEW.intent_id AND work_id = NEW.work_id AND state = 'reconciling'; SELECT CASE WHEN changes() != 1 THEN RAISE(ABORT, 'binding requires reconciling owner') END; END",
        "CREATE TRIGGER sandbox_bindings_no_update BEFORE UPDATE ON sandbox_bindings BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
        "CREATE TRIGGER sandbox_bindings_no_delete BEFORE DELETE ON sandbox_bindings WHEN EXISTS (SELECT 1 FROM works WHERE id = OLD.work_id) BEGIN SELECT RAISE(ABORT, 'sandbox bindings are immutable'); END",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    let legacy_digest = "c".repeat(64);
    sqlx::query(
        "INSERT INTO sandbox_bindings \
         (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, \
          image_evidence, binding_digest, admitted_at) \
         VALUES (?, ?, 'legacy-workspace-id', 'dw-aaaaaaaaaaaaaaaa', \
                 'legacy-sandbox-id', 'ds-aaaaaaaaaaaaaaaa', 'generation-1', 1, ?, ?, ?, ?)",
    )
    .bind(id.as_str())
    .bind(&claimed.intent.id)
    .bind("b".repeat(64))
    .bind(IMAGE)
    .bind(&legacy_digest)
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("PRAGMA user_version = 6")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let upgraded = WorkStore::open(home.path()).await.unwrap();
    assert_eq!(
        upgraded
            .sandbox_binding(&id)
            .await
            .unwrap()
            .unwrap()
            .binding_digest,
        legacy_digest
    );
    drop(upgraded);
    let pool = SqlitePool::connect(&format!("sqlite:{}", database.display()))
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .unwrap(),
        10
    );
}

struct ScriptBoundary {
    inventories: VecDeque<Result<WorkSandboxInventory, ReconcileFailure>>,
    workspace_result: Result<(), ReconcileFailure>,
    sandbox_result: Result<(), ReconcileFailure>,
    verified: Result<VerifiedRuntime, ReconcileFailure>,
    workspace_requests: Vec<raw::CreateWorkspaceRequest>,
    sandbox_requests: Vec<raw::CreateSandboxRequest>,
}

impl WorkSandboxBoundary for ScriptBoundary {
    fn inventory(
        &mut self,
        _target: &WorkSandboxTarget,
    ) -> impl std::future::Future<Output = Result<WorkSandboxInventory, ReconcileFailure>> + Send
    {
        let result = self.inventories.pop_front().unwrap();
        async move { result }
    }

    fn create_workspace(
        &mut self,
        request: raw::CreateWorkspaceRequest,
    ) -> impl std::future::Future<Output = Result<(), ReconcileFailure>> + Send {
        self.workspace_requests.push(request);
        let result = self.workspace_result.clone();
        async move { result }
    }

    fn create_sandbox(
        &mut self,
        request: raw::CreateSandboxRequest,
    ) -> impl std::future::Future<Output = Result<(), ReconcileFailure>> + Send {
        self.sandbox_requests.push(request);
        let result = self.sandbox_result.clone();
        async move { result }
    }

    fn verify_runtime(
        &mut self,
        _target: &WorkSandboxTarget,
    ) -> impl std::future::Future<Output = Result<VerifiedRuntime, ReconcileFailure>> + Send {
        let result = self.verified.clone();
        async move { result }
    }
}

fn full_inventory(target: &WorkSandboxTarget) -> WorkSandboxInventory {
    WorkSandboxInventory {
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
            phase: raw::proto::SandboxPhase::Ready as i32,
        }],
    }
}

fn verified() -> VerifiedRuntime {
    VerifiedRuntime {
        sandbox_id: "sandbox-id".into(),
        runtime_generation: "generation-1".into(),
        policy_version: 1,
        policy_hash: "b".repeat(64),
    }
}

#[tokio::test]
async fn unknown_create_outcome_keeps_attempt_and_inventory_resolves_the_retry() {
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).unwrap();
    let mut uncertain = ScriptBoundary {
        inventories: VecDeque::from([Ok(WorkSandboxInventory {
            workspaces: vec![],
            sandboxes: vec![],
        })]),
        workspace_result: Err(ReconcileFailure::Retryable(
            ReconcileRetryReason::GatewayUnavailable,
        )),
        sandbox_result: Ok(()),
        verified: Ok(verified()),
        workspace_requests: vec![],
        sandbox_requests: vec![],
    };
    assert_eq!(
        reconcile_once(&store, &claimed, &mut uncertain)
            .await
            .unwrap(),
        ReconcileOutcome::Retryable(ReconcileRetryReason::GatewayUnavailable)
    );
    assert_eq!(
        uncertain.workspace_requests[0].request_id,
        claimed.attempt_id
    );
    assert_eq!(claim(&store, &id).await.attempt_id, claimed.attempt_id);

    let inventory = full_inventory(&target);
    let mut recovered = ScriptBoundary {
        inventories: VecDeque::from([Ok(inventory.clone()), Ok(inventory)]),
        workspace_result: Ok(()),
        sandbox_result: Ok(()),
        verified: Ok(verified()),
        workspace_requests: vec![],
        sandbox_requests: vec![],
    };
    assert!(matches!(
        reconcile_once(&store, &claimed, &mut recovered)
            .await
            .unwrap(),
        ReconcileOutcome::Bound(_)
    ));
    assert!(recovered.workspace_requests.is_empty());
    assert!(recovered.sandbox_requests.is_empty());
}

#[tokio::test]
async fn completed_sandbox_is_verified_and_bound_as_a_successful_runtime() {
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).unwrap();
    let mut completed = full_inventory(&target);
    completed.sandboxes[0].phase = raw::proto::SandboxPhase::Completed as i32;
    let mut boundary = ScriptBoundary {
        inventories: VecDeque::from([Ok(completed.clone()), Ok(completed)]),
        workspace_result: Ok(()),
        sandbox_result: Ok(()),
        verified: Ok(verified()),
        workspace_requests: vec![],
        sandbox_requests: vec![],
    };

    assert!(matches!(
        reconcile_once(&store, &claimed, &mut boundary)
            .await
            .unwrap(),
        ReconcileOutcome::Bound(_)
    ));
    assert!(boundary.workspace_requests.is_empty());
    assert!(boundary.sandbox_requests.is_empty());
}

#[tokio::test]
async fn inventory_identity_drift_after_runtime_verification_fails_closed() {
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work().await;
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).unwrap();
    let initial = full_inventory(&target);
    let mut drifted = initial.clone();
    drifted.workspaces[0].id = "replacement-workspace".into();
    let mut boundary = ScriptBoundary {
        inventories: VecDeque::from([Ok(initial), Ok(drifted)]),
        workspace_result: Ok(()),
        sandbox_result: Ok(()),
        verified: Ok(verified()),
        workspace_requests: vec![],
        sandbox_requests: vec![],
    };
    assert!(matches!(
        reconcile_once(&store, &claimed, &mut boundary).await,
        Err(WorkStoreError::NeedsAttention)
    ));
    let reconciliation = store.sandbox_reconciliation(&id).await.unwrap().unwrap();
    assert_eq!(
        reconciliation.state,
        SandboxReconciliationState::NeedsAttention
    );
    assert_eq!(
        reconciliation.reason_code.as_deref(),
        Some("runtime_changed")
    );
}

fn owns_labels(observed: &HashMap<String, String>, target: &WorkSandboxTarget) -> bool {
    target
        .labels
        .iter()
        .all(|(key, value)| observed.get(key) == Some(value))
}

async fn cleanup_live_owned(
    client: &OpenShellClient,
    target: &WorkSandboxTarget,
    binding: Option<&SandboxBinding>,
) -> Result<(), String> {
    let mut boundary = OpenShellWorkBoundary::new(client);
    let inventory = boundary
        .inventory(target)
        .await
        .map_err(|error| format!("cleanup inventory failed: {error:?}"))?;
    let matching = inventory
        .workspaces
        .iter()
        .filter(|workspace| workspace.name == target.workspace_name)
        .collect::<Vec<_>>();
    if matching.is_empty() {
        return Ok(());
    }
    if matching.len() != 1 || !owns_labels(&matching[0].labels, target) {
        return Err("cleanup refused a foreign or duplicate workspace".into());
    }
    if inventory.sandboxes.len() > 1 {
        return Err("cleanup refused duplicate sandboxes".into());
    }
    if let Some(sandbox) = inventory.sandboxes.first() {
        if sandbox.name != target.sandbox_name
            || !owns_labels(&sandbox.labels, target)
            || binding.is_some_and(|binding| binding.sandbox_id != sandbox.id)
        {
            return Err("cleanup refused a foreign sandbox".into());
        }
        let scoped = client.workspace(&target.workspace_name);
        let deletion = scoped
            .delete_sandbox(
                &target.sandbox_name,
                DeleteOptions {
                    allow_missing: true,
                },
            )
            .await
            .map_err(|error| format!("owned sandbox deletion failed: {error}"))?;
        scoped
            .wait_deleted(
                &target.sandbox_name,
                StdDuration::from_secs(120),
                deletion.sandbox_id.as_deref(),
            )
            .await
            .map_err(|error| format!("owned sandbox deletion wait failed: {error}"))?;
    }
    client
        .delete_workspace(
            &target.workspace_name,
            DeleteOptions {
                allow_missing: true,
            },
        )
        .await
        .map_err(|error| format!("owned workspace deletion failed: {error}"))?;
    let deadline = Instant::now() + StdDuration::from_secs(120);
    loop {
        let mut boundary = OpenShellWorkBoundary::new(client);
        let inventory = boundary
            .inventory(target)
            .await
            .map_err(|error| format!("final cleanup inventory failed: {error:?}"))?;
        if inventory
            .workspaces
            .iter()
            .all(|workspace| workspace.name != target.workspace_name)
            && inventory.sandboxes.is_empty()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("owned inventory was not empty before cleanup timeout".into());
        }
        tokio::time::sleep(StdDuration::from_millis(500)).await;
    }
}

#[cfg(target_os = "linux")]
async fn local_model_server() -> (String, JoinHandle<()>, Arc<Mutex<Vec<serde_json::Value>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            observed.lock().expect("model requests").push(body);
            async {
                axum::Json(serde_json::json!({
                    "id": "chatcmpl-unit8-live",
                    "object": "chat.completion",
                    "created": 0,
                    "model": "zai/GLM-4.7",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": "Unit 8 live graph completed."
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 1,
                        "completion_tokens": 1,
                        "total_tokens": 2
                    }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("model listener");
    let endpoint = format!(
        "http://{}/v1",
        listener.local_addr().expect("model listener address")
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve local model");
    });
    (endpoint, server, requests)
}

#[cfg(target_os = "linux")]
fn stage_isolated_host_policy(document: &[u8]) {
    assert_eq!(
        std::env::var("DECEPTICON_ISOLATED_WORK_POLICY_TEST").as_deref(),
        Ok("1")
    );
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(
        mountinfo.lines().any(|line| {
            line.split_whitespace().nth(4) == Some("/") && line.contains(" - tmpfs ")
        })
    );
    assert!(mountinfo.lines().any(|line| {
        line.split_whitespace().nth(4) == Some("/workspace") && line.contains(" - tmpfs ")
    }));
    assert!(!std::path::Path::new("/workspace/plan/roe.json").exists());
    std::fs::create_dir_all("/workspace/plan").unwrap();
    std::fs::write("/workspace/plan/roe.json", document).unwrap();
}

#[tokio::test]
#[ignore = "requires retained OpenShell 0.1.12 and digest-pinned sandbox image"]
async fn live_reconciliation_creates_binds_replays_and_cleans_owned_resources() {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1"),
        "set DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST=1"
    );
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .expect("connect retained OpenShell gateway");
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .expect("authenticated gateway client");
    let gateway = grpc
        .get_gateway_info(raw::proto::GetGatewayInfoRequest {})
        .await
        .expect("gateway identity")
        .into_inner();
    assert_eq!(gateway.gateway_version, "0.1.12");
    assert!(gateway.compute_drivers.iter().any(|driver| {
        driver.name == "docker"
            && driver
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.driver_version == "0.1.12")
    }));

    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work_with_image(&image).await;
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).expect("live target");
    let mut initial_boundary = OpenShellWorkBoundary::new(&client);
    let initial = initial_boundary
        .inventory(&target)
        .await
        .expect("initial inventory");
    assert!(
        initial
            .workspaces
            .iter()
            .all(|workspace| workspace.name != target.workspace_name),
        "deterministic live workspace already exists"
    );
    assert!(initial.sandboxes.is_empty());

    let started = Instant::now();
    let result: Result<SandboxBinding, String> = async {
        let deadline = Instant::now() + StdDuration::from_secs(180);
        let binding = loop {
            let mut boundary = OpenShellWorkBoundary::new(&client);
            match reconcile_once(&store, &claimed, &mut boundary).await {
                Ok(ReconcileOutcome::Bound(binding)) => break *binding,
                Ok(ReconcileOutcome::Retryable(_)) if Instant::now() < deadline => {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                Ok(ReconcileOutcome::Retryable(reason)) => {
                    return Err(format!("live reconciliation timed out after {reason}"));
                }
                Err(error) => {
                    let reconciliation = store
                        .sandbox_reconciliation(&id)
                        .await
                        .map_err(|state_error| {
                            format!(
                                "live reconciliation failed: {error}; state read failed: {state_error}"
                            )
                        })?;
                    let mut diagnostic_boundary = OpenShellWorkBoundary::new(&client);
                    let inventory = diagnostic_boundary
                        .inventory(&target)
                        .await
                        .map_err(|inventory_error| {
                            format!(
                                "live reconciliation failed: {error}; state={reconciliation:?}; inventory read failed: {inventory_error:?}"
                            )
                        })?;
                    let mut grpc = client
                        .raw_grpc_fresh()
                        .await
                        .map_err(|grpc_error| format!("diagnostic auth failed: {grpc_error}"))?;
                    let snapshot = grpc
                        .get_sandbox(raw::GetSandboxRequest {
                            workspace_scope: Some(raw::proto::workspace_selector(
                                &target.workspace_name,
                            )),
                            name: target.sandbox_name.clone(),
                        })
                        .await
                        .map_err(|snapshot_error| {
                            format!("diagnostic sandbox read failed: {snapshot_error}")
                        })?
                        .into_inner();
                    return Err(format!(
                        "live reconciliation failed: {error}; state={reconciliation:?}; inventory={inventory:?}; snapshot={snapshot:?}"
                    ));
                }
            }
        };
        match store
            .claim_sandbox_reconciliation(&id)
            .await
            .map_err(|error| format!("admitted replay failed: {error}"))?
        {
            SandboxReconciliationClaimOutcome::Admitted(replayed) if replayed == binding => {}
            other => return Err(format!("admitted replay changed binding: {other:?}")),
        }
        let mut after_boundary = OpenShellWorkBoundary::new(&client);
        let after = after_boundary
            .inventory(&target)
            .await
            .map_err(|error| format!("bound inventory failed: {error:?}"))?;
        let owned_workspaces = after
            .workspaces
            .iter()
            .filter(|workspace| workspace.name == target.workspace_name)
            .collect::<Vec<_>>();
        if owned_workspaces.len() != 1
            || after.sandboxes.len() != 1
            || owned_workspaces[0].id != binding.workspace_id
            || after.sandboxes[0].id != binding.sandbox_id
        {
            return Err("admitted replay changed owned inventory".into());
        }
        Ok(binding)
    }
    .await;

    let cleanup = cleanup_live_owned(&client, &target, result.as_ref().ok()).await;
    if let Err(error) = cleanup {
        panic!("live cleanup failed after {result:?}: {error}");
    }
    let binding = result.expect("live create, verify, bind and replay");
    println!(
        "live reconciliation workspace={} workspace_id={} sandbox={} sandbox_id={} elapsed_ms={} final_owned_inventory=0",
        binding.workspace_name,
        binding.workspace_id,
        binding.sandbox_name,
        binding.sandbox_id,
        started.elapsed().as_millis()
    );
}

#[tokio::test]
#[ignore = "requires retained OpenShell 0.1.12 and digest-pinned sandbox image"]
async fn live_http_admission_restarts_replays_and_cleans_owned_resources() {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1"),
        "set DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST=1"
    );
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .expect("connect retained OpenShell gateway");
    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work_with_image(&image).await;
    let intent = store.execution_intent(&id).await.unwrap().unwrap();
    let target = Arc::new(std::sync::Mutex::new(None::<WorkSandboxTarget>));
    let runner: ReconciliationRunner = Arc::new({
        let client = client.clone();
        let target = target.clone();
        move |store, claim| {
            let client = client.clone();
            let target = target.clone();
            Box::pin(async move {
                let expected = WorkSandboxTarget::from_claim(&claim)?;
                *target.lock().expect("target lock") = Some(expected);
                let mut boundary = OpenShellWorkBoundary::new(&client);
                reconcile_once(&store, &claim, &mut boundary).await
            })
        }
    });
    let (url, server) =
        serve_admission_http(store.clone(), WorkExecutionRuntime::new(None, Some(runner))).await;
    let admission = format!(
        "{url}/v1/works/{}/execution-intents/{}/admission",
        id.as_str(),
        intent.id
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .default_headers({
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(
                "x-decepticon-work-auth",
                data_encoding::HEXLOWER
                    .encode(&HTTP_SECRET)
                    .parse()
                    .unwrap(),
            );
            headers
        })
        .build()
        .unwrap();
    let started = Instant::now();
    let result: Result<(SandboxBinding, WorkSandboxTarget), String> = async {
        let deadline = Instant::now() + StdDuration::from_secs(180);
        let admitted = loop {
            let response = http
                .post(&admission)
                .body("")
                .send()
                .await
                .map_err(|error| format!("HTTP admission failed: {error}"))?;
            match response.status() {
                StatusCode::OK => {
                    break response
                        .json::<SandboxAdmissionView>()
                        .await
                        .map_err(|error| format!("admission response failed: {error}"))?;
                }
                StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                    if Instant::now() < deadline =>
                {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                status => {
                    let body = response.text().await.unwrap_or_default();
                    return Err(format!("HTTP admission stopped at {status}: {body}"));
                }
            }
        };
        if admitted.state != "admitted" {
            return Err(format!("HTTP admission returned {}", admitted.state));
        }
        let current = http
            .get(&admission)
            .send()
            .await
            .map_err(|error| format!("HTTP admission GET failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("HTTP admission GET status failed: {error}"))?
            .json::<SandboxAdmissionView>()
            .await
            .map_err(|error| format!("HTTP admission GET body failed: {error}"))?;
        if current != admitted {
            return Err("HTTP GET did not return the admitted receipt".into());
        }
        let binding = store
            .sandbox_binding(&id)
            .await
            .map_err(|error| format!("binding read failed: {error}"))?
            .ok_or_else(|| "admitted HTTP state has no binding".to_owned())?;
        let target = target
            .lock()
            .expect("target lock")
            .clone()
            .ok_or_else(|| "HTTP runner did not capture its exact target".to_owned())?;
        let mut boundary = OpenShellWorkBoundary::new(&client);
        let before_restart = boundary
            .inventory(&target)
            .await
            .map_err(|error| format!("pre-restart inventory failed: {error:?}"))?;
        server.abort();
        let (restart_url, restart_server) = serve_admission_http(
            store.clone(),
            WorkExecutionRuntime::new(None, Some(openshell_reconciliation_runner(client.clone()))),
        )
        .await;
        let restart_admission = format!(
            "{restart_url}/v1/works/{}/execution-intents/{}/admission",
            id.as_str(),
            intent.id
        );
        let replay = http
            .post(restart_admission)
            .body("")
            .send()
            .await
            .map_err(|error| format!("restart replay failed: {error}"))?;
        if replay.status() != StatusCode::OK {
            return Err(format!("restart replay returned {}", replay.status()));
        }
        let replay = replay
            .json::<SandboxAdmissionView>()
            .await
            .map_err(|error| format!("restart replay body failed: {error}"))?;
        restart_server.abort();
        if replay != admitted {
            return Err("restart replay changed the admission receipt".into());
        }
        let mut boundary = OpenShellWorkBoundary::new(&client);
        let after_restart = boundary
            .inventory(&target)
            .await
            .map_err(|error| format!("post-restart inventory failed: {error:?}"))?;
        if after_restart != before_restart {
            return Err("restart replay changed owned inventory".into());
        }
        Ok((binding, target))
    }
    .await;
    server.abort();

    let captured = target.lock().expect("target lock").clone();
    let binding = result.as_ref().ok().map(|(binding, _)| binding);
    if let Some(target) = captured.as_ref()
        && let Err(error) = cleanup_live_owned(&client, target, binding).await
    {
        panic!("live HTTP cleanup failed after {result:?}: {error}");
    }
    let (binding, _target) = result.expect("live HTTP create, bind, restart and replay");
    println!(
        "live HTTP reconciliation workspace={} workspace_id={} sandbox={} sandbox_id={} elapsed_ms={} final_owned_inventory=0",
        binding.workspace_name,
        binding.workspace_id,
        binding.sandbox_name,
        binding.sandbox_id,
        started.elapsed().as_millis()
    );
}

#[tokio::test]
#[ignore = "requires retained OpenShell 0.1.12 and digest-pinned sandbox image"]
async fn live_http_runtime_reattaches_the_same_managed_daemon_and_cleans_owned_resources() {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1"),
        "set DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST=1"
    );
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .expect("connect retained OpenShell gateway");
    let mut grpc = client
        .raw_grpc_fresh()
        .await
        .expect("authenticated gateway client");
    let gateway = grpc
        .get_gateway_info(raw::proto::GetGatewayInfoRequest {})
        .await
        .expect("gateway identity")
        .into_inner();
    assert_eq!(gateway.gateway_version, "0.1.12");
    assert!(gateway.compute_drivers.iter().any(|driver| {
        driver.name == "docker"
            && driver
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.driver_version == "0.1.12")
    }));

    let PendingWork {
        home: _home,
        store,
        id,
    } = pending_work_with_image(&image).await;
    let intent = store.execution_intent(&id).await.unwrap().unwrap();
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).expect("live runtime target");
    let mut initial_boundary = OpenShellWorkBoundary::new(&client);
    let initial = initial_boundary
        .inventory(&target)
        .await
        .expect("initial runtime inventory");
    assert!(
        initial
            .workspaces
            .iter()
            .all(|workspace| workspace.name != target.workspace_name),
        "deterministic runtime workspace already exists"
    );
    assert!(initial.sandboxes.is_empty());
    let headers = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-decepticon-work-auth",
            data_encoding::HEXLOWER
                .encode(&HTTP_SECRET)
                .parse()
                .unwrap(),
        );
        headers
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap();
    let started = Instant::now();
    let mut first_server = None;
    let mut second_server = None;
    let result: Result<(SandboxBinding, String, u64, String), String> = async {
        let first_registry = WorkRuntimeRegistry::new(store.clone(), client.clone());
        let first_execution = WorkExecutionRuntime::new(
            None,
            Some(openshell_reconciliation_runner(client.clone())),
        )
        .with_runtime_registry(first_registry.clone());
        let (url, server) = serve_admission_http(store.clone(), first_execution).await;
        first_server = Some(server);
        let admission_url = format!(
            "{url}/v1/works/{}/execution-intents/{}/admission",
            id.as_str(),
            intent.id
        );
        let runtime_url = format!(
            "{url}/v1/works/{}/execution-intents/{}/runtime",
            id.as_str(),
            intent.id
        );
        let deadline = Instant::now() + StdDuration::from_secs(180);
        loop {
            let response = http
                .post(&admission_url)
                .body("")
                .send()
                .await
                .map_err(|error| format!("HTTP admission failed: {error}"))?;
            match response.status() {
                StatusCode::OK => break,
                StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                    if Instant::now() < deadline =>
                {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                status => {
                    let body = response.text().await.unwrap_or_default();
                    return Err(format!("HTTP admission stopped at {status}: {body}"));
                }
            }
        }
        let binding = store
            .sandbox_binding(&id)
            .await
            .map_err(|error| format!("binding read failed: {error}"))?
            .ok_or_else(|| "runtime admission has no immutable binding".to_owned())?;

        let ready = http
            .post(&runtime_url)
            .body("")
            .send()
            .await
            .map_err(|error| format!("runtime attach failed: {error}"))?;
        if ready.status() != StatusCode::OK {
            return Err(format!(
                "runtime attach returned {}: {}",
                ready.status(),
                ready.text().await.unwrap_or_default()
            ));
        }
        let ready = ready
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("runtime ready body failed: {error}"))?;
        let ready = exact_runtime_view(ready)?;
        if ready.state != "ready" || ready.binding_digest != binding.binding_digest {
            return Err(format!("runtime returned a foreign ready view: {ready:?}"));
        }
        let attached = http
            .get(&runtime_url)
            .send()
            .await
            .map_err(|error| format!("runtime GET failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("runtime GET status failed: {error}"))?
            .json::<WorkRuntimeView>()
            .await
            .map_err(|error| format!("runtime GET body failed: {error}"))?;
        if attached.state != "attached"
            || attached.work_id != ready.work_id
            || attached.intent_id != ready.intent_id
            || attached.binding_digest != ready.binding_digest
        {
            return Err("runtime GET changed the attached identity".into());
        }
        let first = first_registry
            .attached(&id, &intent.id)
            .await
            .map_err(|error| format!("first registry read failed: {error}"))?;
        let first_identity = first.managed_identity().clone();
        let executed = first
            .daemon()
            .execute("printf unit5-runtime-live", Some(10))
            .await
            .map_err(|error| format!("guarded daemon request failed: {error}"))?;
        if executed.output != "unit5-runtime-live" || executed.exit_code != Some(0) {
            return Err(format!("guarded daemon request changed output: {executed:?}"));
        }
        drop(first);
        let server = first_server.take().expect("first server");
        server.abort();
        let _ = server.await;
        drop(first_registry);

        let second_registry = WorkRuntimeRegistry::new(store.clone(), client.clone());
        let second_execution = WorkExecutionRuntime::new(None, None)
            .with_runtime_registry(second_registry.clone());
        let (restart_url, server) = serve_admission_http(store.clone(), second_execution).await;
        second_server = Some(server);
        let restart_runtime_url = format!(
            "{restart_url}/v1/works/{}/execution-intents/{}/runtime",
            id.as_str(),
            intent.id
        );
        let replay = http
            .post(&restart_runtime_url)
            .body("")
            .send()
            .await
            .map_err(|error| format!("runtime restart attach failed: {error}"))?;
        if replay.status() != StatusCode::OK {
            return Err(format!(
                "runtime restart attach returned {}: {}",
                replay.status(),
                replay.text().await.unwrap_or_default()
            ));
        }
        let replay = replay
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("runtime restart body failed: {error}"))?;
        let replay = exact_runtime_view(replay)?;
        if replay != ready {
            return Err("runtime restart changed the ready receipt".into());
        }
        let second = second_registry
            .attached(&id, &intent.id)
            .await
            .map_err(|error| format!("second registry read failed: {error}"))?;
        let second_identity = second.managed_identity().clone();
        if second_identity != first_identity {
            return Err(format!(
                "managed daemon identity changed across restart: first={first_identity:?} second={second_identity:?}"
            ));
        }
        let executed = second
            .daemon()
            .execute("printf unit5-runtime-restart", Some(10))
            .await
            .map_err(|error| format!("restart guarded request failed: {error}"))?;
        if executed.output != "unit5-runtime-restart" || executed.exit_code != Some(0) {
            return Err(format!("restart guarded request changed output: {executed:?}"));
        }
        Ok((
            binding,
            replay.binding_digest,
            second_identity.pid,
            second_identity.start,
        ))
    }
    .await;

    if let Some(server) = first_server.take() {
        server.abort();
        let _ = server.await;
    }
    if let Some(server) = second_server.take() {
        server.abort();
        let _ = server.await;
    }
    let binding = result.as_ref().ok().map(|(binding, _, _, _)| binding);
    if let Err(error) = cleanup_live_owned(&client, &target, binding).await {
        panic!("live runtime cleanup failed after {result:?}: {error}");
    }
    let (binding, digest, pid, daemon_start) = result.expect("live runtime restart and reattach");
    println!(
        "live HTTP runtime workspace={} workspace_id={} sandbox={} sandbox_id={} binding_digest={} managed_pid={} managed_start={} elapsed_ms={} final_owned_inventory=0",
        binding.workspace_name,
        binding.workspace_id,
        binding.sandbox_name,
        binding.sandbox_id,
        digest,
        pid,
        daemon_start,
        started.elapsed().as_millis()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires retained OpenShell 0.1.12 and digest-pinned sandbox image"]
async fn live_work_server_process_restart_reopens_store_and_reattaches_runtime() {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1"),
        "set DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST=1"
    );
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let cleanup_client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .expect("connect retained OpenShell gateway");
    let PendingWork { home, store, id } = pending_work_with_image(&image).await;
    let intent = store.execution_intent(&id).await.unwrap().unwrap();
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).expect("process restart target");
    drop(claimed);
    drop(store);

    let headers = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-decepticon-work-auth",
            data_encoding::HEXLOWER
                .encode(&HTTP_SECRET)
                .parse()
                .unwrap(),
        );
        headers
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap();
    let result: Result<(SandboxBinding, WorkRuntimeView), String> = async {
        let first = WorkServerProcess::start(home.path(), &endpoint, Some(&image))?;
        let admission_url = format!(
            "{}/v1/works/{}/execution-intents/{}/admission",
            first.url,
            id.as_str(),
            intent.id
        );
        let runtime_url = format!(
            "{}/v1/works/{}/execution-intents/{}/runtime",
            first.url,
            id.as_str(),
            intent.id
        );
        let deadline = Instant::now() + StdDuration::from_secs(180);
        loop {
            let response = http
                .post(&admission_url)
                .body("")
                .send()
                .await
                .map_err(|error| format!("first-process admission request: {error}"))?;
            match response.status() {
                StatusCode::OK => break,
                StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                    if Instant::now() < deadline =>
                {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                status => {
                    return Err(format!(
                        "first-process admission stopped at {status}: {}",
                        response.text().await.unwrap_or_default()
                    ));
                }
            }
        }
        let first_ready = http
            .post(&runtime_url)
            .body("")
            .send()
            .await
            .map_err(|error| format!("first-process runtime attach: {error}"))?
            .error_for_status()
            .map_err(|error| format!("first-process runtime status: {error}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("first-process runtime body: {error}"))?;
        let first_ready = exact_runtime_view(first_ready)?;
        first.stop()?;

        let reopened = WorkStore::open(home.path())
            .await
            .map_err(|error| format!("reopen WorkStore: {error}"))?;
        let binding = reopened
            .sandbox_binding(&id)
            .await
            .map_err(|error| format!("read process binding: {error}"))?
            .ok_or_else(|| "process binding is missing".to_owned())?;
        drop(reopened);
        let second = WorkServerProcess::start(home.path(), &endpoint, None)?;
        let second_runtime_url = format!(
            "{}/v1/works/{}/execution-intents/{}/runtime",
            second.url,
            id.as_str(),
            intent.id
        );
        let second_ready = http
            .post(&second_runtime_url)
            .body("")
            .send()
            .await
            .map_err(|error| format!("second-process runtime attach: {error}"))?
            .error_for_status()
            .map_err(|error| format!("second-process runtime status: {error}"))?
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("second-process runtime body: {error}"))?;
        let second_ready = exact_runtime_view(second_ready)?;
        if second_ready != first_ready {
            return Err("process restart changed the runtime receipt".into());
        }
        second.stop()?;
        Ok((binding, second_ready))
    }
    .await;

    let binding = result.as_ref().ok().map(|(binding, _)| binding);
    if let Err(error) = cleanup_live_owned(&cleanup_client, &target, binding).await {
        panic!("process restart cleanup failed after {result:?}: {error}");
    }
    let (binding, receipt) = result.expect("work_server process restart and reattachment");
    println!(
        "live work_server process restart workspace={} sandbox={} binding_digest={} final_owned_inventory=0",
        binding.workspace_name, binding.sandbox_name, receipt.binding_digest
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires retained OpenShell 0.1.12 and digest-pinned sandbox image"]
async fn live_quantum_invocation_reattaches_binding_runs_graph_and_cleans_owned_resources() {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1"),
        "set DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST=1"
    );
    let endpoint =
        std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").expect("set DECEPTICON_OPENSHELL_ENDPOINT");
    let image =
        std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
    let cleanup_client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .expect("connect retained OpenShell gateway");
    let PendingWork { home, store, id } = pending_work_with_image(&image).await;
    let intent = store.execution_intent(&id).await.unwrap().unwrap();
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).expect("live Quantum target");
    stage_isolated_host_policy(&claimed.roe_document);
    drop(claimed);

    let model_home = tempfile::tempdir().expect("model fixture directory");
    let model_key = model_home.path().join("model.key");
    std::fs::write(&model_key, "unit8-local-model-key").expect("model fixture key");
    let (model_endpoint, model_server, model_requests) = local_model_server().await;
    let mut process = Some(
        WorkServerProcess::start_with_model(
            home.path(),
            &endpoint,
            Some(&image),
            Some(QuantumModelRoute {
                base_url: &model_endpoint,
                key_file: &model_key,
                model: "zai/GLM-4.7",
            }),
        )
        .expect("start Quantum work_server"),
    );
    let headers = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-decepticon-work-auth",
            data_encoding::HEXLOWER
                .encode(&HTTP_SECRET)
                .parse()
                .unwrap(),
        );
        headers
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap();
    let started = Instant::now();
    let result: Result<(SandboxBinding, serde_json::Value), String> = async {
        let process = process.as_ref().expect("Quantum work_server");
        let admission_url = format!(
            "{}/v1/works/{}/execution-intents/{}/admission",
            process.url,
            id.as_str(),
            intent.id
        );
        let invocation_url = format!(
            "{}/v1/works/{}/execution-intents/{}/quantum-invocations",
            process.url,
            id.as_str(),
            intent.id
        );
        let run_url = format!(
            "{}/v1/works/{}/execution-intents/{}/quantum-run",
            process.url,
            id.as_str(),
            intent.id
        );
        let admission_deadline = Instant::now() + StdDuration::from_secs(180);
        loop {
            let response = http
                .post(&admission_url)
                .body("")
                .send()
                .await
                .map_err(|error| format!("Quantum admission request: {error}"))?;
            match response.status() {
                StatusCode::OK => break,
                StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                    if Instant::now() < admission_deadline =>
                {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                status => {
                    return Err(format!(
                        "Quantum admission stopped at {status}: {}",
                        response.text().await.unwrap_or_default()
                    ));
                }
            }
        }
        let binding = store
            .sandbox_binding(&id)
            .await
            .map_err(|error| format!("read Quantum binding: {error}"))?
            .ok_or_else(|| "Quantum admission has no binding".to_owned())?;
        let request_id = uuid::Uuid::new_v4().to_string();
        let invocation = http
            .post(&invocation_url)
            .json(&serde_json::json!({
                "operation": "start",
                "request_id": request_id
            }))
            .send()
            .await
            .map_err(|error| format!("Quantum invocation request: {error}"))?;
        if invocation.status() != StatusCode::OK {
            return Err(format!(
                "Quantum invocation returned {}: {}",
                invocation.status(),
                invocation.text().await.unwrap_or_default()
            ));
        }
        let invocation = invocation
            .json::<serde_json::Value>()
            .await
            .map_err(|error| format!("Quantum invocation body: {error}"))?;
        if invocation["run_id"].as_str().is_none()
            || !matches!(invocation["status"].as_str(), Some("preparing" | "running"))
        {
            return Err(format!(
                "Quantum invocation response is invalid: {invocation}"
            ));
        }
        let run_deadline = Instant::now() + StdDuration::from_secs(90);
        loop {
            let run = http
                .get(&run_url)
                .send()
                .await
                .map_err(|error| format!("Quantum run readback: {error}"))?
                .error_for_status()
                .map_err(|error| format!("Quantum run readback status: {error}"))?
                .json::<serde_json::Value>()
                .await
                .map_err(|error| format!("Quantum run readback body: {error}"))?;
            match run["status"].as_str() {
                Some("completed") => break Ok((binding, run)),
                Some("failed" | "cancelled" | "outcome_unknown") => {
                    break Err(format!("Quantum run ended unsuccessfully: {run}"));
                }
                _ if Instant::now() < run_deadline => {
                    tokio::time::sleep(StdDuration::from_millis(100)).await;
                }
                _ => break Err(format!("Quantum run did not finish before timeout: {run}")),
            }
        }
    }
    .await;

    let stop = process
        .take()
        .expect("Quantum work_server")
        .stop()
        .map_err(|error| format!("stop Quantum work_server: {error}"));
    let binding = result.as_ref().ok().map(|(binding, _)| binding);
    let cleanup = cleanup_live_owned(&cleanup_client, &target, binding).await;
    model_server.abort();
    if let Err(error) = stop {
        panic!("Quantum work_server stop failed after {result:?}: {error}");
    }
    if let Err(error) = cleanup {
        panic!("live Quantum cleanup failed after {result:?}: {error}");
    }
    let (binding, run) = result.expect("live Quantum invocation completes");
    let events = run["events"].as_array().expect("Quantum event list");
    let kinds = events
        .iter()
        .filter_map(|event| event["kind"].as_str())
        .collect::<Vec<_>>();
    for expected in [
        "attempt_claimed",
        "attempt_dispatched",
        "observation",
        "attempt_completed",
    ] {
        assert!(kinds.contains(&expected), "missing {expected}: {kinds:?}");
    }
    let requests = model_requests.lock().expect("model requests");
    assert_eq!(requests.len(), 1, "unexpected model requests: {requests:?}");
    let messages = requests[0]["messages"]
        .as_array()
        .expect("production model messages");
    assert!(
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"].as_str()
                    == Some("Begin the approved engagement. Read /workspace/plan/roe.json before target-facing work and stay within that scope.")
        }),
        "approved input did not reach the production graph"
    );
    assert!(
        requests[0]["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "production graph exposed no work-bound tools"
    );
    println!(
        "live Quantum invocation workspace={} sandbox={} binding_digest={} events={} model_requests=1 elapsed_ms={} final_owned_inventory=0",
        binding.workspace_name,
        binding.sandbox_name,
        binding.binding_digest,
        events.len(),
        started.elapsed().as_millis()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated OpenShell 0.1.12 and a digest-pinned sandbox image"]
async fn live_work_graph_refuses_missing_host_roe_before_model_dispatch() {
    live_work_graph_policy_refusal_before_model_dispatch(false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires isolated OpenShell 0.1.12 and a digest-pinned sandbox image"]
async fn live_work_graph_refuses_changed_valid_host_roe_before_model_dispatch() {
    live_work_graph_policy_refusal_before_model_dispatch(true).await;
}

#[cfg(target_os = "linux")]
async fn live_work_graph_policy_refusal_before_model_dispatch(changed_valid_policy: bool) {
    assert_eq!(
        std::env::var("DECEPTICON_OPENSHELL_RECONCILIATION_LIVE_TEST").as_deref(),
        Ok("1")
    );
    if !changed_valid_policy {
        assert!(
            !std::path::Path::new("/workspace/plan/roe.json").exists(),
            "this probe requires a missing host-side policy"
        );
    }
    let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT").unwrap();
    let image = std::env::var("DECEPTICON_OPENSHELL_IMAGE").unwrap();
    let cleanup_client = OpenShellClient::connect(client_config(&endpoint).expect("gateway TLS"))
        .await
        .unwrap();
    let PendingWork { home, store, id } = pending_work_with_image(&image).await;
    let intent = store.execution_intent(&id).await.unwrap().unwrap();
    let claimed = claim(&store, &id).await;
    let target = WorkSandboxTarget::from_claim(&claimed).unwrap();
    if changed_valid_policy {
        let mut changed: serde_json::Value = serde_json::from_slice(&claimed.roe_document).unwrap();
        changed["isolated_test_marker"] = serde_json::json!("changed-valid-policy");
        stage_isolated_host_policy(&serde_json::to_vec(&changed).unwrap());
    }
    drop(claimed);
    let model_home = tempfile::tempdir().unwrap();
    let model_key = model_home.path().join("model.key");
    std::fs::write(&model_key, "isolated-work-policy-model-key").unwrap();
    let (model_endpoint, model_server, model_requests) = local_model_server().await;
    let process = WorkServerProcess::start_with_model(
        home.path(),
        &endpoint,
        Some(&image),
        Some(QuantumModelRoute {
            base_url: &model_endpoint,
            key_file: &model_key,
            model: "zai/GLM-4.7",
        }),
    )
    .unwrap();
    let headers = {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-decepticon-work-auth",
            data_encoding::HEXLOWER
                .encode(&HTTP_SECRET)
                .parse()
                .unwrap(),
        );
        headers
    };
    let http = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap();
    let result: Result<(SandboxBinding, serde_json::Value), String> = async {
        let admission_url = format!(
            "{}/v1/works/{}/execution-intents/{}/admission",
            process.url,
            id.as_str(),
            intent.id
        );
        let deadline = Instant::now() + StdDuration::from_secs(180);
        loop {
            let response = http.post(&admission_url).body("").send().await.unwrap();
            match response.status() {
                StatusCode::OK => break,
                StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
                    if Instant::now() < deadline =>
                {
                    tokio::time::sleep(StdDuration::from_millis(500)).await;
                }
                status => return Err(format!("admission {status}")),
            }
        }
        let binding = store.sandbox_binding(&id).await.unwrap().unwrap();
        let invocation_url = format!(
            "{}/v1/works/{}/execution-intents/{}/quantum-invocations",
            process.url,
            id.as_str(),
            intent.id
        );
        let response = http
            .post(invocation_url)
            .json(&serde_json::json!({
                "operation": "start",
                "request_id": uuid::Uuid::new_v4().to_string()
            }))
            .send()
            .await
            .unwrap();
        if response.status() != StatusCode::OK {
            return Err(format!("invocation {}", response.status()));
        }
        let run_url = format!(
            "{}/v1/works/{}/execution-intents/{}/quantum-run",
            process.url,
            id.as_str(),
            intent.id
        );
        let deadline = Instant::now() + StdDuration::from_secs(30);
        loop {
            let run = http
                .get(&run_url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap();
            if matches!(
                run["status"].as_str(),
                Some(
                    "failed"
                        | "retryable"
                        | "completed"
                        | "paused"
                        | "cancelled"
                        | "outcome_unknown"
                )
            ) {
                break Ok((binding, run));
            }
            if Instant::now() >= deadline {
                break Err("Work run did not stop after missing policy".into());
            }
            tokio::time::sleep(StdDuration::from_millis(100)).await;
        }
    }
    .await;
    let stop = process.stop();
    let binding = result.as_ref().ok().map(|(binding, _)| binding);
    let cleanup = cleanup_live_owned(&cleanup_client, &target, binding).await;
    model_server.abort();
    stop.expect("stop work_server");
    cleanup.expect("remove isolated sandbox and workspace");
    let (_, run) = result.expect("isolated WorkV1 probe");
    assert_eq!(model_requests.lock().unwrap().len(), 0);
    assert_eq!(run["status"], "failed", "{run}");
    let events = run["events"].as_array().unwrap();
    assert!(
        events.iter().any(|event| event["kind"] == "attempt_failed"),
        "{run}"
    );
    if changed_valid_policy {
        assert!(
            events
                .iter()
                .any(|event| event["kind"] == "attempt_dispatched"),
            "{run}"
        );
    }
    println!(
        "approved WorkV1 policy refusal changed_valid={} status={} events={} model_requests=0",
        changed_valid_policy,
        run["status"],
        events.len()
    );
}
