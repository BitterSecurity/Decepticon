use decepticon_quantum_runtime::work_store::WorkStore;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

#[cfg(any(target_os = "linux", windows))]
use chrono::{Duration as ChronoDuration, Utc};
#[cfg(any(target_os = "linux", windows))]
use decepticon_quantum_runtime::work_store::{
    BoundSandboxAuthorization, ClaimDecision, ClaimOperation, ExecutionIntent, PinnedSandboxImage,
    ProcessInstanceId, QuantumRunId, QuantumRunState, RunGraphPin, RunRequestId, SandboxBinding,
    Sha256Digest,
};
#[cfg(any(target_os = "linux", windows))]
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
#[cfg(any(target_os = "linux", windows))]
use uuid::Uuid;

const SECRET: [u8; 32] = [0x57; 32];

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(home: &Path) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_work_server"))
        .arg("--home")
        .arg(home)
        .args(["--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn work server");
    child
        .stdin
        .take()
        .expect("bootstrap stdin")
        .write_all(&SECRET)
        .expect("bootstrap secret");
    child
}

fn read_port(child: &mut Child) -> u16 {
    let stdout = child.stdout.take().expect("server stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });
    let line = match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(line)) => line,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server did not announce a port: {other:?}");
        }
    };
    assert!(line.len() <= 32);
    let port = serde_json::from_str::<serde_json::Value>(&line).expect("JSON startup line")["port"]
        .as_u64()
        .expect("port number");
    u16::try_from(port).expect("u16 port")
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("child status") {
            return status;
        }
        assert!(Instant::now() < deadline, "duplicate server stayed alive");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(any(target_os = "linux", windows))]
async fn seed_claimed_quantum_run(home: &Path) -> QuantumRunId {
    let store = WorkStore::open(home).await.unwrap();
    let work = store
        .create_from_first_message("quantum-recovery", "Assess example.test")
        .await
        .unwrap();
    let database = home.join("state/engagements/index.sqlite");
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(database)
            .foreign_keys(true),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE works SET state = 'approved' WHERE id = ?")
        .bind(work.id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    let owner_nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
        .bind(work.id.as_str())
        .fetch_one(&pool)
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
    .execute(&pool)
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
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO roe_publications (work_id, state, updated_at) VALUES (?, 'approved', ?)",
    )
    .bind(work.id.as_str())
    .bind(&now)
    .execute(&pool)
    .await
    .unwrap();
    let image = PinnedSandboxImage::parse(&format!(
        "registry.example/decepticon@sha256:{}",
        "55".repeat(32)
    ))
    .unwrap();
    sqlx::query(
        "INSERT INTO execution_intents \
         (id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, turn_id, \
          turn_sequence, operator_action_id, roe_sha256, policy_sha256, sandbox_image, created_at) \
         VALUES (?, ?, 'intent-request', ?, ?, 1, ?, 1, ?, ?, ?, ?, ?)",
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
    .execute(&pool)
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
    .execute(&pool)
    .await
    .unwrap();
    let sandbox_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sandbox_bindings \
         (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
          runtime_generation, effective_policy_version, effective_policy_sha256, image_evidence, \
          binding_digest, admitted_at) VALUES (?, ?, 'workspace-id', 'workspace-name', ?, \
          'sandbox-name', 'runtime-generation', 1, ?, 'image-evidence', ?, ?)",
    )
    .bind(work.id.as_str())
    .bind(&intent_id)
    .bind(&sandbox_id)
    .bind(&effective_policy_sha256)
    .bind(&binding_digest)
    .bind(&now)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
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
        sandbox_id,
        sandbox_name: "sandbox-name".into(),
        runtime_generation: "runtime-generation".into(),
        effective_policy_version: 1,
        effective_policy_sha256,
        image_evidence: Some("image-evidence".into()),
        binding_digest,
        admitted_at: now,
    };
    let sampled_at = Utc::now();
    let authorization = BoundSandboxAuthorization {
        intent,
        binding,
        canonical_workspace: home.join("workspace"),
        roe_document: vec![1, 2, 3],
        sampled_at,
        authorized_from: sampled_at - ChronoDuration::minutes(1),
        expires_at: sampled_at + ChronoDuration::hours(1),
    };
    let graph = RunGraphPin::new("work_v1", Sha256Digest::of_bytes(b"graph-v1")).unwrap();
    let run = store
        .ensure_quantum_run(&authorization, &graph)
        .await
        .unwrap();
    let decision = store
        .claim_quantum_attempt(
            &run.id,
            run.revision,
            &RunRequestId::new(),
            ClaimOperation::Start,
            &ProcessInstanceId::new(),
            &Sha256Digest::of_bytes(b"start"),
        )
        .await
        .unwrap();
    assert!(matches!(decision, ClaimDecision::Claimed(_)));
    run.id
}

#[tokio::test]
async fn one_server_per_home_restarts_after_exit_and_leaves_other_home_free() {
    let home = tempfile::tempdir().unwrap();
    let other_home = tempfile::tempdir().unwrap();
    let mut first = Server(spawn(home.path()));
    assert_ne!(read_port(&mut first.0), 0);

    let mut duplicate = spawn(home.path());
    assert!(!wait_exit(&mut duplicate).success());
    let mut duplicate_output = String::new();
    duplicate
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut duplicate_output)
        .unwrap();
    assert!(duplicate_output.is_empty(), "duplicate announced a port");
    let mut duplicate_error = String::new();
    duplicate
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut duplicate_error)
        .unwrap();
    assert!(
        duplicate_error.contains("ServerAlreadyRunning"),
        "duplicate failed for a different reason: {duplicate_error}"
    );
    assert!(first.0.try_wait().unwrap().is_none());
    assert!(
        WorkStore::open(home.path())
            .await
            .unwrap()
            .list()
            .await
            .unwrap()
            .is_empty()
    );

    let mut independent = Server(spawn(other_home.path()));
    assert_ne!(read_port(&mut independent.0), 0);
    drop(independent);
    drop(first);

    let mut restarted = Server(spawn(home.path()));
    assert_ne!(read_port(&mut restarted.0), 0);
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn startup_classifies_pre_dispatch_retry_and_post_dispatch_ambiguity_before_listening() {
    let home = tempfile::tempdir().unwrap();
    let run_id = seed_claimed_quantum_run(home.path()).await;

    let mut first = Server(spawn(home.path()));
    assert_ne!(read_port(&mut first.0), 0);
    let inspected = WorkStore::open(home.path()).await.unwrap();
    let retryable = inspected.quantum_run(&run_id).await.unwrap().unwrap();
    assert_eq!(retryable.state, QuantumRunState::Retryable);
    drop(inspected);
    drop(first);

    let store = WorkStore::open(home.path()).await.unwrap();
    let retry = store
        .claim_quantum_attempt(
            &run_id,
            retryable.revision,
            &RunRequestId::new(),
            ClaimOperation::Retry,
            &ProcessInstanceId::new(),
            &Sha256Digest::of_bytes(b"retry"),
        )
        .await
        .unwrap();
    let ClaimDecision::Claimed(retry) = retry else {
        panic!("retry did not issue a claim capability");
    };
    let mut pending = retry.into_pending_dispatch();
    store.commit_quantum_dispatch(&mut pending).await.unwrap();
    drop(store);

    let mut second = Server(spawn(home.path()));
    assert_ne!(read_port(&mut second.0), 0);
    let inspected = WorkStore::open(home.path()).await.unwrap();
    let unknown = inspected.quantum_run(&run_id).await.unwrap().unwrap();
    assert_eq!(unknown.state, QuantumRunState::OutcomeUnknown);
    drop(inspected);
    drop(second);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_lease_path_is_rejected_before_port_announcement() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    WorkStore::open(home.path()).await.unwrap();
    let target = home.path().join("sentinel");
    std::fs::write(&target, b"unchanged").unwrap();
    symlink(
        &target,
        home.path()
            .join("state")
            .join("engagements")
            .join(".work-server.lock"),
    )
    .unwrap();
    let mut server = spawn(home.path());
    assert!(!wait_exit(&mut server).success());
    let mut output = String::new();
    server
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), b"unchanged");
}
