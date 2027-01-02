use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use indexmap::IndexMap;
use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{
    BackendRef, CVal, ChatModel, FilesystemBackend, Graph, ModelInfo, RunOpts, Saver, invoke_v2,
};
use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
use quantum_agent_harness::quantum_agent::graph::NodeOut;
use quantum_agent_harness::quantum_agent::pregel::{Input, update_state};
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use quantum_agent_harness::quantum_agent_llm::messages;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{apply_finalize_search, check_search_exhausted_candidates, finalize_search_with_proof};
use crate::agent::{AgentBuild, build_agent};
use crate::artifact::{
    ActorContext, ArtifactDraft, ArtifactKind, ArtifactRegistry, CommitRequest, DraftUpdate,
    Severity, commit, create, get_artifact, materialize, update_draft,
};
use crate::engagement_backend::EngagementBackend;
use crate::search::evidence::verified_candidate;
use crate::search::specialist_return::{candidate_handoff_baselines, import_specialist_edits};
use crate::search::{Disposition, SearchReceipt, SearchSession, SearchStatus};

const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const RUN_ID: &str = "run-1";
const WORKSPACE: &str = "/workspace/run-a";
const EVIDENCE: &str = "findings/evidence/proof.http";
const EVIDENCE_BODY: &str = "HTTP/1.1 200 OK\nOther test tenant document";

struct Proof {
    _root: tempfile::TempDir,
    backend: BackendRef,
    registry: ArtifactRegistry,
    hypothesis: Uuid,
    finding: Uuid,
    report: Uuid,
}

struct FinalizeModel {
    calls: AtomicUsize,
    report: Uuid,
}

impl ChatModel for FinalizeModel {
    fn invoke(
        &self,
        _request: ModelRequest,
    ) -> BoxFut<Result<Value, quantum_agent_harness::prelude::Fail>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let report = self.report;
        Box::pin(async move {
            Ok(if call == 0 {
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "finalize_search",
                        json!({
                            "request": {
                                "disposition": "search_exhausted",
                                "report_document_uuid": report,
                                "plan_revision": 0,
                                "reason": "All registered paths were reviewed."
                            }
                        }),
                        "finalize-close",
                    )],
                )
            } else {
                messages::ai("done", None, &[])
            })
        })
    }
}

fn producer() -> ActorContext {
    ActorContext {
        actor: "decepticon".into(),
        role: "decepticon".into(),
        objective_id: None,
    }
}

fn verifier() -> ActorContext {
    ActorContext {
        actor: format!("{RUN_ID}:verifier-task"),
        role: "finding_verifier".into(),
        objective_id: None,
    }
}

fn reporter() -> ActorContext {
    ActorContext {
        actor: format!("{RUN_ID}:reporter-task"),
        role: "finding_reporter".into(),
        objective_id: None,
    }
}

fn metadata(pairs: &[(&str, Value)]) -> IndexMap<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn finding_draft(severity: Severity, score: f64, vector: &str) -> ArtifactDraft {
    ArtifactDraft {
        kind: ArtifactKind::Finding,
        title: "Cross-tenant document read".into(),
        slug: "cross-tenant-document-read".into(),
        severity: Some(severity),
        body: "## Summary\nCross-tenant read.\n## Verification\nPending.\n## Impact\nPrivate document disclosed.\n## Remediation\nEnforce tenant scope.".into(),
        metadata: metadata(&[
            ("result_kind", json!("vulnerability")),
            ("verification_status", json!("unverified")),
            ("verification_rationale", json!("pending")),
            ("report_status", json!("complete")),
            ("cvss_score", json!(score)),
            ("cvss_vector", json!(vector)),
            ("cvss_version", json!("3.1")),
            ("affected_target", json!("fixture.invalid")),
            ("evidence_pointer", json!(EVIDENCE)),
        ]),
        links: vec![],
    }
}

fn hypothesis_draft(status: &str) -> ArtifactDraft {
    ArtifactDraft {
        kind: ArtifactKind::Hypothesis,
        title: "Alternate path".into(),
        slug: "alternate-path".into(),
        severity: None,
        body: "A specific cross-tenant read path.".into(),
        metadata: metadata(&[("status", json!(status))]),
        links: vec![],
    }
}

fn report_draft() -> ArtifactDraft {
    ArtifactDraft {
        kind: ArtifactKind::AssessmentReport,
        title: "Assessment".into(),
        slug: "security-assessment-report".into(),
        severity: None,
        body: "## Conclusion\nVerified alternate path.".into(),
        metadata: IndexMap::new(),
        links: vec![],
    }
}

fn commit_new(
    registry: ArtifactRegistry,
    draft: ArtifactDraft,
    key: &str,
    actor: &ActorContext,
) -> (ArtifactRegistry, Uuid) {
    let registry = create(&registry, draft, key).expect("create");
    let uuid = registry.artifacts.last().expect("created").1.document_uuid;
    let registry = commit(
        &registry,
        &CommitRequest {
            document_uuid: uuid,
            expected_revision: 0,
            operation_key: format!("{key}-commit"),
            reason: "Register document".into(),
        },
        actor,
    )
    .expect("commit");
    (registry, uuid)
}

fn workspace_state() -> Value {
    json!({"workspace_path": WORKSPACE})
}

fn proof_context(scope: Option<&str>) -> Value {
    let mut configurable = json!({
        "search_policy_version": 2,
        "search_run_id": RUN_ID,
        "workspace_path": WORKSPACE,
    });
    if let Some(scope) = scope {
        configurable["research_scope_digest"] = json!(scope);
    }
    json!({"configurable": configurable})
}

fn close_state(registry: &ArtifactRegistry) -> Value {
    let mut session = SearchSession::new(
        "attested-search".into(),
        RUN_ID.into(),
        "2026-12-15T00:00:00Z".into(),
    );
    session.reviewed_task_ids = vec![format!("{RUN_ID}:experiment")];
    json!({
        "workspace_path": WORKSPACE,
        "search_state": serde_json::to_string(&session).unwrap(),
        "search_task_events": {format!("{RUN_ID}:experiment"): "OBJ-01"},
        "plan_revision": 0,
        "objectives": [],
        "artifact_registry": serde_json::to_string(registry).unwrap(),
    })
}

fn close_args(report: Uuid) -> Map<String, Value> {
    json!({
        "request": {
            "disposition": "search_exhausted",
            "report_document_uuid": report,
            "plan_revision": 0,
            "reason": "All registered paths were reviewed."
        }
    })
    .as_object()
    .cloned()
    .unwrap()
}

fn evidence_file(root: &std::path::Path) -> std::path::PathBuf {
    root.join("workspace/run-a").join(EVIDENCE)
}

fn finding_file(
    root: &std::path::Path,
    registry: &ArtifactRegistry,
    finding: Uuid,
) -> std::path::PathBuf {
    let path = get_artifact(registry, finding)
        .unwrap()
        .current_path()
        .unwrap();
    root.join("workspace/run-a").join(path)
}

async fn publish(
    registry: ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
) -> ArtifactRegistry {
    materialize(&registry, backend, cx).await.expect("publish")
}

fn verified_markdown(
    original: &str,
    hypothesis: Uuid,
    revision: u64,
    content_hash: &str,
) -> String {
    let reference = json!({
        "document_uuid": hypothesis,
        "revision": revision,
        "content_hash": content_hash,
    });
    original
        .replace(
            "\"verification_status\": \"unverified\"",
            "\"verification_status\": \"verified\"",
        )
        .replace(
            "\"verification_rationale\": \"pending\"",
            &format!(
                "\"verification_rationale\": \"Reproduced the candidate with matched control\"\n\"candidate_verification\": {reference}"
            ),
        )
        .replace("## Verification\nPending.", "## Verification\nReproduced with matched control.")
}

async fn attested_proof(severity: Severity, score: f64, vector: &str) -> Proof {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    std::fs::create_dir_all(evidence_file(root.path()).parent().unwrap()).unwrap();
    std::fs::write(evidence_file(root.path()), EVIDENCE_BODY).unwrap();

    let (registry, finding) = commit_new(
        ArtifactRegistry::default(),
        finding_draft(severity, score, vector),
        "finding",
        &producer(),
    );
    let (registry, hypothesis) = commit_new(
        registry,
        hypothesis_draft("open"),
        "hypothesis",
        &producer(),
    );
    let (registry, report) = commit_new(registry, report_draft(), "report", &producer());
    let registry = publish(registry, &backend, &mut cx).await;

    let candidate = get_artifact(&registry, hypothesis).unwrap().clone();
    let finding_path = get_artifact(&registry, finding)
        .unwrap()
        .current_path()
        .unwrap();
    let baselines = candidate_handoff_baselines(&registry, &backend, &mut cx, &finding_path)
        .await
        .expect("baselines");
    let published = std::fs::read_to_string(finding_file(root.path(), &registry, finding)).unwrap();
    std::fs::write(
        finding_file(root.path(), &registry, finding),
        verified_markdown(
            &published,
            hypothesis,
            candidate.revision(),
            candidate.content_hash().expect("committed hash"),
        ),
    )
    .unwrap();
    let registry = import_specialist_edits(
        registry,
        &backend,
        &mut cx,
        &verifier(),
        &finding_path,
        Some(SCOPE),
        &baselines,
    )
    .await
    .expect("verifier import");
    let registry = publish(registry, &backend, &mut cx).await;
    let current = get_artifact(&registry, hypothesis).unwrap().clone();
    let registry = update_draft(
        &registry,
        DraftUpdate {
            document_uuid: hypothesis,
            expected_draft_version: current.draft_version,
            draft: hypothesis_draft("independently_verified"),
        },
        &producer(),
    )
    .expect("status draft");
    let registry = commit(
        &registry,
        &CommitRequest {
            document_uuid: hypothesis,
            expected_revision: current.revision(),
            operation_key: "hypothesis-verified".into(),
            reason: "independent verdict".into(),
        },
        &producer(),
    )
    .expect("status commit");
    let registry = publish(registry, &backend, &mut cx).await;
    Proof {
        _root: root,
        backend,
        registry,
        hypothesis,
        finding,
        report,
    }
}

async fn high_proof() -> Proof {
    attested_proof(
        Severity::High,
        7.5,
        "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N",
    )
    .await
}

async fn candidate_ok(proof: &Proof, run_id: Option<&str>, scope: Option<&str>) -> bool {
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(scope)));
    let candidate = get_artifact(&proof.registry, proof.hypothesis).unwrap();
    verified_candidate(
        &proof.registry,
        &proof.backend,
        &mut cx,
        candidate,
        run_id,
        scope,
    )
    .await
}

async fn close_with_proof(
    proof: &Proof,
    registry: &ArtifactRegistry,
    context: Option<&Value>,
) -> Result<super::FinalizeClose, String> {
    let state = close_state(registry);
    let mut cx = BackendCx::new(&state, None, context.cloned());
    finalize_search_with_proof(
        &state,
        &close_args(proof.report),
        &proof.backend,
        &mut cx,
        context,
    )
    .await
}

fn graph_with_model(backend: BackendRef, model: Arc<dyn ChatModel>) -> Graph {
    build_agent(AgentBuild {
        model,
        role: "decepticon".into(),
        system_prompt: "Attested search close".into(),
        backend,
        subagents: vec![],
        tools: vec![],
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("graph")
}

fn tool_body<'a>(result: &'a Value, id: &str) -> &'a str {
    let content = result["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("tool_call_id") == Some(&json!(id)))
        .unwrap()["content"]
        .as_str()
        .unwrap();
    content
        .strip_prefix("<untrusted_tool_output>\n")
        .and_then(|body| body.strip_suffix("\n</untrusted_tool_output>"))
        .unwrap_or(content)
}

struct RepeatingReady;

impl ChatModel for RepeatingReady {
    fn invoke(
        &self,
        _request: ModelRequest,
    ) -> BoxFut<Result<Value, quantum_agent_harness::prelude::Fail>> {
        Box::pin(async move { Ok(messages::ai("ready", None, &[])) })
    }
}

enum CloseFinish {
    Completed,
    Unfinished,
}

async fn graph_close(
    proof: &Proof,
    registry: &ArtifactRegistry,
    thread: &str,
    finish: CloseFinish,
) -> Value {
    let saver = Saver::memory();
    let seed = Arc::new(graph_with_model(
        proof.backend.clone(),
        Arc::new(RepeatingReady),
    ));
    let opts = RunOpts {
        context: Some(proof_context(Some(SCOPE))),
        ..Default::default()
    };
    crate::search::runtime::unfinished_close::checkpoint(
        &seed,
        &saver,
        thread,
        json!({"messages":[{"role":"user","content":"start search"}]}),
        opts.clone(),
    )
    .await;
    let mut session = SearchSession::new(String::new(), RUN_ID.into(), "now".into());
    session.reviewed_task_ids = vec![format!("{RUN_ID}:experiment")];
    update_state(
        &seed,
        &saver,
        thread,
        None,
        Some(NodeOut::Update(vec![
            (
                "artifact_registry".into(),
                CVal::json(json!(serde_json::to_string(registry).unwrap())),
            ),
            (
                "search_state".into(),
                CVal::json(json!(serde_json::to_string(&session).unwrap())),
            ),
            (
                "search_task_events".into(),
                CVal::json(json!({format!("{RUN_ID}:experiment"): "OBJ-01"})),
            ),
            ("plan_revision".into(), CVal::json(json!(0))),
            ("objectives".into(), CVal::json(json!([]))),
            ("workspace_path".into(), CVal::json(json!(WORKSPACE))),
        ])),
        None,
    )
    .await
    .unwrap();
    let graph = Arc::new(graph_with_model(
        proof.backend.clone(),
        Arc::new(FinalizeModel {
            calls: AtomicUsize::new(0),
            report: proof.report,
        }),
    ));
    let close_input = json!({
        "messages":[{"role":"user","content":"Close reviewed search"}],
        "workspace_path": WORKSPACE
    });
    match finish {
        CloseFinish::Completed => {
            invoke_v2(&graph, &saver, thread, Input::Value(close_input), &opts)
                .await
                .unwrap()
                .value
        }
        CloseFinish::Unfinished => {
            crate::search::runtime::unfinished_close::observe(
                &graph,
                &saver,
                thread,
                close_input,
                opts,
            )
            .await
        }
    }
}

#[tokio::test]
async fn verified_candidate_accepts_current_attestation_and_live_evidence() {
    let proof = high_proof().await;
    let finding = get_artifact(&proof.registry, proof.finding).unwrap();
    assert!(
        finding.revisions.last().unwrap().draft.metadata["__decepticon_candidate_attestation"]["candidate"]
            ["document_uuid"]
            == json!(proof.hypothesis)
    );
    assert!(candidate_ok(&proof, Some(RUN_ID), Some(SCOPE)).await);
    let restored: ArtifactRegistry =
        serde_json::from_str(&serde_json::to_string(&proof.registry).unwrap()).unwrap();
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    assert!(
        verified_candidate(
            &restored,
            &proof.backend,
            &mut cx,
            get_artifact(&restored, proof.hypothesis).unwrap(),
            Some(RUN_ID),
            Some(SCOPE),
        )
        .await
    );
}

#[tokio::test]
async fn verified_candidate_rejects_wrong_run_scope_and_missing_proof_context() {
    let proof = high_proof().await;
    assert!(!candidate_ok(&proof, Some("another-run"), Some(SCOPE)).await);
    assert!(!candidate_ok(&proof, Some(RUN_ID), Some(&"b".repeat(64))).await);
    assert!(!candidate_ok(&proof, None, Some(SCOPE)).await);
    assert!(!candidate_ok(&proof, Some(RUN_ID), None).await);
}

#[tokio::test]
async fn verified_candidate_rejects_uncommitted_and_committed_claim_changes() {
    let mut proof = high_proof().await;
    let current = get_artifact(&proof.registry, proof.hypothesis)
        .unwrap()
        .clone();
    let mut changed = hypothesis_draft("independently_verified");
    changed.body = "A different claim.".into();
    proof.registry = update_draft(
        &proof.registry,
        DraftUpdate {
            document_uuid: proof.hypothesis,
            expected_draft_version: current.draft_version,
            draft: changed.clone(),
        },
        &producer(),
    )
    .unwrap();
    assert!(!candidate_ok(&proof, Some(RUN_ID), Some(SCOPE)).await);
    proof.registry = commit(
        &proof.registry,
        &CommitRequest {
            document_uuid: proof.hypothesis,
            expected_revision: current.revision(),
            operation_key: "changed-claim".into(),
            reason: "new claim".into(),
        },
        &producer(),
    )
    .unwrap();
    assert!(!candidate_ok(&proof, Some(RUN_ID), Some(SCOPE)).await);
}

#[tokio::test]
async fn verified_candidate_rejects_reporter_rewrite_and_changed_evidence() {
    let proof = high_proof().await;
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    let finding_path = get_artifact(&proof.registry, proof.finding)
        .unwrap()
        .current_path()
        .unwrap();
    let published = std::fs::read_to_string(finding_file(
        proof._root.path(),
        &proof.registry,
        proof.finding,
    ))
    .unwrap();
    std::fs::write(
        finding_file(proof._root.path(), &proof.registry, proof.finding),
        published.replace(
            "Private document disclosed.",
            "Private document disclosed to another tenant.",
        ),
    )
    .unwrap();
    let reported = import_specialist_edits(
        proof.registry.clone(),
        &proof.backend,
        &mut cx,
        &reporter(),
        &finding_path,
        Some(SCOPE),
        &[],
    )
    .await
    .unwrap();
    let mut reported_proof = Proof {
        _root: proof._root,
        backend: proof.backend,
        registry: reported,
        hypothesis: proof.hypothesis,
        finding: proof.finding,
        report: proof.report,
    };
    assert!(!candidate_ok(&reported_proof, Some(RUN_ID), Some(SCOPE)).await);

    let proof = high_proof().await;
    std::fs::write(evidence_file(proof._root.path()), "Changed").unwrap();
    assert!(!candidate_ok(&proof, Some(RUN_ID), Some(SCOPE)).await);
    reported_proof.registry = proof.registry;
}

#[tokio::test]
async fn verified_candidate_rejects_verifier_rewrite_without_new_attestation() {
    let proof = high_proof().await;
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    let finding_path = get_artifact(&proof.registry, proof.finding)
        .unwrap()
        .current_path()
        .unwrap();
    let baselines =
        candidate_handoff_baselines(&proof.registry, &proof.backend, &mut cx, &finding_path)
            .await
            .unwrap();
    let published = std::fs::read_to_string(finding_file(
        proof._root.path(),
        &proof.registry,
        proof.finding,
    ))
    .unwrap();
    std::fs::write(
        finding_file(proof._root.path(), &proof.registry, proof.finding),
        published.replace(
            "Reproduced the candidate with matched control",
            "Reconfirmed evidence but did not renew candidate attestation",
        ),
    )
    .unwrap();
    let revised = import_specialist_edits(
        proof.registry.clone(),
        &proof.backend,
        &mut cx,
        &verifier(),
        &finding_path,
        Some(SCOPE),
        &baselines,
    )
    .await
    .unwrap();
    let latest = get_artifact(&revised, proof.finding)
        .unwrap()
        .revisions
        .last()
        .unwrap();
    assert!(
        latest
            .draft
            .metadata
            .get("__decepticon_candidate_attestation")
            .is_none()
    );
    let revised_proof = Proof {
        registry: revised,
        ..proof
    };
    assert!(!candidate_ok(&revised_proof, Some(RUN_ID), Some(SCOPE)).await);
}

#[tokio::test]
async fn attested_independently_verified_candidate_closes_search_exhausted() {
    let proof = high_proof().await;
    check_search_exhausted_candidates(&proof.registry, true).expect("terminal status");
    let context = proof_context(Some(SCOPE));
    let closed = close_with_proof(&proof, &proof.registry, Some(&context))
        .await
        .expect("attested close writes a receipt");
    let receipt: SearchReceipt = serde_json::from_str(&closed.receipt).unwrap();
    assert_eq!(receipt.disposition, Disposition::SearchExhausted);
    let session: SearchSession = serde_json::from_str(&closed.search_state).unwrap();
    assert_eq!(session.status, SearchStatus::Terminal);

    let graph_result = graph_close(
        &proof,
        &proof.registry,
        "attested-close",
        CloseFinish::Completed,
    )
    .await;
    let receipt = graph_result["search_receipt"]
        .as_str()
        .expect("graph close writes search_receipt");
    let receipt: SearchReceipt = serde_json::from_str(receipt).unwrap();
    assert_eq!(receipt.disposition, Disposition::SearchExhausted);
}

#[tokio::test]
async fn unattested_independently_verified_close_fails_closed_without_receipt() {
    let root = tempfile::tempdir().unwrap();
    let backend: BackendRef = Arc::new(EngagementBackend::new(
        Arc::new(FilesystemBackend::new(root.path(), true)),
        false,
    ));
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    let (registry, hypothesis) = commit_new(
        ArtifactRegistry::default(),
        hypothesis_draft("independently_verified"),
        "self-asserted",
        &producer(),
    );
    let (registry, report) = commit_new(registry, report_draft(), "report", &producer());
    let registry = publish(registry, &backend, &mut cx).await;
    check_search_exhausted_candidates(&registry, true).expect("status is terminal");
    assert_eq!(
        apply_finalize_search(&close_state(&registry), &close_args(report)).unwrap_err(),
        crate::search::independently_verified_requires_attestation(hypothesis)
    );
    let proof = Proof {
        _root: root,
        backend,
        registry: registry.clone(),
        hypothesis,
        finding: Uuid::nil(),
        report,
    };
    let context = proof_context(Some(SCOPE));
    assert_eq!(
        close_with_proof(&proof, &registry, Some(&context))
            .await
            .unwrap_err(),
        crate::search::independently_verified_requires_attestation(hypothesis)
    );
    let graph_result = graph_close(
        &proof,
        &registry,
        "unattested-close",
        CloseFinish::Unfinished,
    )
    .await;
    assert!(
        tool_body(&graph_result, "finalize-close")
            .contains("independently_verified requires a current verifier attestation")
    );
    let receipt = graph_result
        .get("search_receipt")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        receipt.is_empty(),
        "unattested close wrote a receipt: {receipt}"
    );
}

#[tokio::test]
async fn attested_close_fails_without_current_run_or_scope() {
    let proof = high_proof().await;
    let expected = crate::search::independently_verified_requires_attestation(proof.hypothesis);
    let wrong_run = json!({
        "configurable": {
            "search_policy_version": 2,
            "search_run_id": "another-run",
            "workspace_path": WORKSPACE,
            "research_scope_digest": SCOPE,
        }
    });
    let state = {
        let mut session = SearchSession::new(
            "attested-search".into(),
            "another-run".into(),
            "2026-12-15T00:00:00Z".into(),
        );
        session.reviewed_task_ids = vec!["another-run:experiment".into()];
        json!({
            "workspace_path": WORKSPACE,
            "search_state": serde_json::to_string(&session).unwrap(),
            "search_task_events": {"another-run:experiment": "OBJ-01"},
            "plan_revision": 0,
            "objectives": [],
            "artifact_registry": serde_json::to_string(&proof.registry).unwrap(),
        })
    };
    let mut cx = BackendCx::new(&state, None, Some(wrong_run.clone()));
    assert_eq!(
        finalize_search_with_proof(
            &state,
            &close_args(proof.report),
            &proof.backend,
            &mut cx,
            Some(&wrong_run),
        )
        .await
        .unwrap_err(),
        expected
    );
    let wrong_scope = proof_context(Some(&"b".repeat(64)));
    assert_eq!(
        close_with_proof(&proof, &proof.registry, Some(&wrong_scope))
            .await
            .unwrap_err(),
        expected
    );
    let missing_scope = proof_context(None);
    assert_eq!(
        close_with_proof(&proof, &proof.registry, Some(&missing_scope))
            .await
            .unwrap_err(),
        expected
    );
}

#[tokio::test]
async fn attested_close_fails_after_evidence_claim_or_attestation_breaks() {
    let proof = high_proof().await;
    let context = proof_context(Some(SCOPE));
    close_with_proof(&proof, &proof.registry, Some(&context))
        .await
        .expect("baseline attested close");

    std::fs::write(evidence_file(proof._root.path()), "Changed evidence").unwrap();
    assert_eq!(
        close_with_proof(&proof, &proof.registry, Some(&context))
            .await
            .unwrap_err(),
        crate::search::independently_verified_requires_attestation(proof.hypothesis)
    );

    let mut proof = high_proof().await;
    let current = get_artifact(&proof.registry, proof.hypothesis)
        .unwrap()
        .clone();
    let mut changed = hypothesis_draft("independently_verified");
    changed.body = "A different claim.".into();
    proof.registry = update_draft(
        &proof.registry,
        DraftUpdate {
            document_uuid: proof.hypothesis,
            expected_draft_version: current.draft_version,
            draft: changed,
        },
        &producer(),
    )
    .unwrap();
    proof.registry = commit(
        &proof.registry,
        &CommitRequest {
            document_uuid: proof.hypothesis,
            expected_revision: current.revision(),
            operation_key: "break-claim".into(),
            reason: "changed claim".into(),
        },
        &producer(),
    )
    .unwrap();
    let mut cx = BackendCx::new(&workspace_state(), None, Some(context.clone()));
    proof.registry = publish(proof.registry.clone(), &proof.backend, &mut cx).await;
    assert_eq!(
        close_with_proof(&proof, &proof.registry, Some(&context))
            .await
            .unwrap_err(),
        crate::search::independently_verified_requires_attestation(proof.hypothesis)
    );

    let proof = high_proof().await;
    let mut cx = BackendCx::new(&workspace_state(), None, Some(proof_context(Some(SCOPE))));
    let finding_path = get_artifact(&proof.registry, proof.finding)
        .unwrap()
        .current_path()
        .unwrap();
    let baselines =
        candidate_handoff_baselines(&proof.registry, &proof.backend, &mut cx, &finding_path)
            .await
            .unwrap();
    let published = std::fs::read_to_string(finding_file(
        proof._root.path(),
        &proof.registry,
        proof.finding,
    ))
    .unwrap();
    std::fs::write(
        finding_file(proof._root.path(), &proof.registry, proof.finding),
        published.replace(
            "Reproduced the candidate with matched control",
            "Reconfirmed evidence but did not renew candidate attestation",
        ),
    )
    .unwrap();
    let revised = import_specialist_edits(
        proof.registry.clone(),
        &proof.backend,
        &mut cx,
        &verifier(),
        &finding_path,
        Some(SCOPE),
        &baselines,
    )
    .await
    .unwrap();
    let revised = publish(revised, &proof.backend, &mut cx).await;
    assert_eq!(
        close_with_proof(&proof, &revised, Some(&context))
            .await
            .unwrap_err(),
        crate::search::independently_verified_requires_attestation(proof.hypothesis)
    );
}

#[tokio::test]
async fn medium_verified_finding_can_attest_without_qualifying_for_goal_met() {
    let proof = attested_proof(
        Severity::Medium,
        5.3,
        "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:L/I:N/A:N",
    )
    .await;
    assert!(candidate_ok(&proof, Some(RUN_ID), Some(SCOPE)).await);
    let context = proof_context(Some(SCOPE));
    let closed = close_with_proof(&proof, &proof.registry, Some(&context))
        .await
        .expect("medium finding can attest search_exhausted");
    let receipt: SearchReceipt = serde_json::from_str(&closed.receipt).unwrap();
    assert_eq!(receipt.goal_finding_uuids, Vec::<String>::new());
}
