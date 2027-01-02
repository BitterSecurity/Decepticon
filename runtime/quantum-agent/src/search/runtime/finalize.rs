use quantum_agent_harness::backends::BackendCx;
use quantum_agent_harness::prelude::{BackendRef, CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::{ToolOutput, ToolRuntime};
use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};
use uuid::Uuid;

use super::{inspection_enabled, inspection_registry};
use crate::artifact::{Artifact, ArtifactKind, ArtifactRegistry, get_artifact};
use crate::opplan::ObjectiveStatus;
use crate::search::coverage::check_open_coverage;
use crate::search::evidence::{qualifying_findings, verified_candidate};
use crate::search::{
    Disposition, SearchEvents, SearchObjective, SearchReceipt, SearchSession, SearchStatus,
    TERMINAL_CANDIDATE_STATUS_TEXT, TERMINAL_CANDIDATE_STATUSES, current_events,
    independently_verified_requires_attestation,
};

const MAX_EXHAUSTION_BLOCKERS: usize = 12;
const MISSING_PREREQUISITES: &str = "Search exhaustion requires a reviewed specialist result and at least one registered hypothesis";
const DESCRIPTION: &str = "Finalize a search with an explicit disposition and committed assessment-report UUID. Requires reconciled OPPLAN, reviewed specialist returns, matching revision and preserved report snapshot. goal_met requires independently verified High/Critical; negatives or report existence never satisfy it. goal_met and search_exhausted require the report to link every info_entry whose coverage needs follow-up. search_exhausted requires every hypothesis and attack plan to be committed with metadata.status set to refuted, blocked, or independently_verified.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalizeSearchRequest {
    disposition: Disposition,
    report_document_uuid: Uuid,
    plan_revision: i64,
    reason: String,
}

#[derive(Debug)]
struct FinalizeClose {
    search_state: String,
    receipt: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalizeArgs {
    request: FinalizeSearchRequest,
}

fn tool_error(message: impl Into<String>, id: &str) -> ToolOutput {
    ToolOutput::Message(quantum_agent_harness::agents::messages::tool_message(
        json!(message.into()),
        id,
        None,
        "error",
    ))
}

fn session_open(state: &Value, context: Option<&Value>) -> bool {
    state
        .as_object()
        .is_some_and(|state| inspection_enabled(state, context))
}

fn python_str_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut rendered = String::with_capacity(value.len() + 2);
    rendered.push(quote);
    for character in value.chars() {
        match character {
            '\\' => rendered.push_str("\\\\"),
            '\n' => rendered.push_str("\\n"),
            '\r' => rendered.push_str("\\r"),
            '\t' => rendered.push_str("\\t"),
            other if other == quote => {
                rendered.push('\\');
                rendered.push(other);
            }
            other if !python_printable(other) => {
                let code = u32::from(other);
                if code <= 0xff {
                    rendered.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    rendered.push_str(&format!("\\u{code:04x}"));
                } else {
                    rendered.push_str(&format!("\\U{code:08x}"));
                }
            }
            other => rendered.push(other),
        }
    }
    rendered.push(quote);
    rendered
}

fn python_printable(character: char) -> bool {
    if character == ' ' {
        return true;
    }
    !matches!(
        get_general_category(character),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::Surrogate
            | GeneralCategory::PrivateUse
            | GeneralCategory::Unassigned
            | GeneralCategory::SpaceSeparator
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    )
}

fn invalid_json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if !number.is_f64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn candidate_status_problem(item: &Artifact) -> Option<String> {
    let status = item
        .revisions
        .last()
        .and_then(|revision| revision.draft.metadata.get("status"));
    if item.revisions.is_empty() {
        return Some("no committed revision".into());
    }
    if item.draft != item.revisions.last().expect("non-empty revisions").draft {
        return Some("uncommitted draft edits".into());
    }
    match status {
        Some(Value::String(value)) if TERMINAL_CANDIDATE_STATUSES.contains(&value.as_str()) => None,
        None | Some(Value::Null) => Some("metadata.status=missing".into()),
        Some(Value::String(value)) => {
            let truncated: String = value.chars().take(64).collect();
            let mut current = python_str_repr(&truncated);
            if value.chars().count() > 64 {
                current.push_str("...");
            }
            Some(format!("metadata.status={current}"))
        }
        Some(other) => Some(format!(
            "metadata.status=invalid {}",
            invalid_json_type(other)
        )),
    }
}

fn exhaustion_blocked_message(unresolved: &[String]) -> String {
    let shown = &unresolved[..unresolved.len().min(MAX_EXHAUSTION_BLOCKERS)];
    let remaining = unresolved.len() - shown.len();
    let extra = if remaining > 0 {
        format!("; {remaining} more: inspect_artifacts to list them")
    } else {
        String::new()
    };
    format!(
        "Search exhaustion is blocked by {} candidate document(s): {}{extra}. Use edit_artifact to set metadata.status to {TERMINAL_CANDIDATE_STATUS_TEXT} only where the evidence supports that outcome, then commit_artifact each changed document. Review alternative paths before retrying finalize_search.",
        unresolved.len(),
        shown.join(", ")
    )
}

fn is_candidate(item: &Artifact) -> bool {
    matches!(
        item.draft.kind,
        ArtifactKind::Hypothesis | ArtifactKind::AttackPlan
    )
}

pub fn check_search_exhausted_candidates(
    registry: &ArtifactRegistry,
    has_reviewed_specialist_result: bool,
) -> Result<(), String> {
    let has_hypothesis = registry
        .artifacts
        .values()
        .any(|item| item.draft.kind == ArtifactKind::Hypothesis);
    if !has_reviewed_specialist_result || !has_hypothesis {
        return Err(MISSING_PREREQUISITES.into());
    }
    let unresolved: Vec<String> = registry
        .artifacts
        .values()
        .filter(|item| is_candidate(item))
        .filter_map(|item| {
            candidate_status_problem(item)
                .map(|problem| format!("{} ({problem})", item.document_uuid))
        })
        .collect();
    if !unresolved.is_empty() {
        return Err(exhaustion_blocked_message(&unresolved));
    }
    Ok(())
}

fn independently_verified_candidates(registry: &ArtifactRegistry) -> Vec<&Artifact> {
    registry
        .artifacts
        .values()
        .filter(|item| is_candidate(item))
        .filter(|item| {
            item.revisions
                .last()
                .and_then(|revision| revision.draft.metadata.get("status"))
                .and_then(Value::as_str)
                == Some("independently_verified")
        })
        .collect()
}

#[cfg(test)]
fn reject_unattested_verified_candidates(registry: &ArtifactRegistry) -> Result<(), String> {
    if let Some(item) = independently_verified_candidates(registry).first() {
        return Err(independently_verified_requires_attestation(
            item.document_uuid,
        ));
    }
    Ok(())
}

async fn require_attested_verified_candidates(
    registry: &ArtifactRegistry,
    backend: &BackendRef,
    cx: &mut BackendCx,
    run_id: &str,
    scope_digest: Option<&str>,
) -> Result<(), String> {
    for item in independently_verified_candidates(registry) {
        if !verified_candidate(registry, backend, cx, item, Some(run_id), scope_digest).await {
            return Err(independently_verified_requires_attestation(
                item.document_uuid,
            ));
        }
    }
    Ok(())
}

fn load_session(state: &Value) -> Result<SearchSession, String> {
    match state.get("search_state") {
        Some(Value::String(raw)) => {
            serde_json::from_str(raw).map_err(|error| format!("invalid search session: {error}"))
        }
        _ => Err("invalid search session checkpoint".into()),
    }
}

fn load_events(state: &Value) -> Result<SearchEvents, String> {
    match state.get("search_task_events") {
        None | Some(Value::Null) => Ok(SearchEvents::default()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid search task events: {error}")),
    }
}

fn current_plan_revision(state: &Value) -> Option<i64> {
    match state.get("plan_revision") {
        None => Some(0),
        Some(Value::Null) => None,
        Some(value) => value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok())),
    }
}

fn load_objectives(state: &Value) -> Result<Vec<SearchObjective>, String> {
    match state.get("objectives") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid objectives: {error}")),
    }
}

fn shared_finalize_gates(
    state: &Value,
    request: &FinalizeSearchRequest,
) -> Result<
    (
        SearchSession,
        ArtifactRegistry,
        SearchEvents,
        Artifact,
        Vec<SearchObjective>,
    ),
    String,
> {
    let session = load_session(state)?;
    if current_plan_revision(state) != Some(request.plan_revision)
        || request.plan_revision != session.reviewed_plan_revision
    {
        return Err("Review current OPPLAN before finalization".into());
    }
    let events = current_events(&session, &load_events(state)?);
    if events.keys().any(|key| {
        !session
            .reviewed_task_ids
            .iter()
            .any(|reviewed| reviewed == key)
    }) {
        return Err("New specialist results require search review".into());
    }
    let objectives = load_objectives(state)?;
    if objectives
        .iter()
        .any(|objective| objective.status.actionable())
    {
        return Err("Reconcile all pending/active objectives before closing".into());
    }
    if request.reason.trim().is_empty() {
        return Err("An evidence-based stopping reason is required".into());
    }
    let registry = inspection_registry(state)?;
    if !registry.materialized {
        return Err("Publish pending document writes before finalizing".into());
    }
    let report = committed_assessment_report(&registry, request.report_document_uuid)?;
    Ok((session, registry, events, report, objectives))
}

fn committed_assessment_report(
    registry: &ArtifactRegistry,
    document_uuid: Uuid,
) -> Result<Artifact, String> {
    let report = get_artifact(registry, document_uuid)
        .map_err(|error| error.to_string())?
        .clone();
    if report.draft.kind != ArtifactKind::AssessmentReport || report.revisions.is_empty() {
        return Err("Commit the single assessment report before finalizing".into());
    }
    let latest = report.revisions.last().expect("non-empty revisions");
    if report.draft != latest.draft {
        return Err("Report has uncommitted draft edits".into());
    }
    if latest
        .draft
        .links
        .iter()
        .any(|link| link.revision.is_none() || link.content_hash.is_none())
    {
        return Err("Final report references must pin UUID, revision and hash".into());
    }
    Ok(report)
}

fn close_search(
    mut session: SearchSession,
    request: &FinalizeSearchRequest,
    report: &Artifact,
    goal_finding_uuids: Vec<String>,
) -> Result<FinalizeClose, String> {
    let version = report
        .revisions
        .last()
        .expect("shared gates require a committed report");
    let receipt = SearchReceipt {
        schema_version: Default::default(),
        thread_id: session.thread_id.clone(),
        run_id: session.run_id.clone(),
        plan_revision: request.plan_revision,
        disposition: request.disposition,
        reason: request.reason.clone(),
        goal_finding_uuids,
        report_document_uuid: report.document_uuid.to_string(),
        report_revision: i64::try_from(version.revision)
            .map_err(|_| "report revision exceeds the receipt range".to_string())?,
        report_sha256: version.markdown_sha256.clone(),
    };
    session.disposition = Some(request.disposition);
    session.reason = request.reason.clone();
    session.status = SearchStatus::Terminal;
    session.plan_revision = request.plan_revision;
    Ok(FinalizeClose {
        search_state: serde_json::to_string(&session).map_err(|error| error.to_string())?,
        receipt: serde_json::to_string(&receipt).map_err(|error| error.to_string())?,
    })
}

fn parse_finalize_args(args: &Map<String, Value>) -> Result<FinalizeSearchRequest, String> {
    serde_json::from_value::<FinalizeArgs>(Value::Object(args.clone()))
        .map(|parsed| parsed.request)
        .map_err(|error| format!("Invalid finalize_search arguments: {error}"))
}

fn reported_latest_revisions(registry: &ArtifactRegistry, report: &Artifact) -> HashSet<String> {
    let latest = report
        .revisions
        .last()
        .expect("shared gates require a committed report");
    latest
        .draft
        .links
        .iter()
        .filter_map(|link| {
            let artifact = registry.artifacts.get(&link.document_uuid.to_string())?;
            (link.revision == Some(artifact.revision())).then(|| link.document_uuid.to_string())
        })
        .collect()
}

fn check_goal_met(
    objectives: &[SearchObjective],
    goals: &[String],
    reported: &HashSet<String>,
) -> Result<(), String> {
    let mut reasons = Vec::new();
    if objectives.is_empty() {
        reasons.push("OPPLAN has no objectives".to_string());
    }
    if goals.is_empty() {
        reasons.push("no qualifying verified High/Critical finding".to_string());
    } else {
        let mut missing: Vec<String> = goals
            .iter()
            .filter(|uuid| !reported.contains(*uuid))
            .cloned()
            .collect();
        if !missing.is_empty() {
            missing.sort();
            reasons.push(format!(
                "assessment report does not pin latest revision of qualifying finding(s): {}",
                missing.join(", ")
            ));
        }
    }
    if objectives
        .iter()
        .any(|objective| objective.status == ObjectiveStatus::Blocked)
    {
        reasons.push("OPPLAN still has blocked objective(s)".to_string());
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success ({})",
            reasons.join("; ")
        ))
    }
}

fn close_landed_disposition(
    request: &FinalizeSearchRequest,
    session: SearchSession,
    registry: ArtifactRegistry,
    events: SearchEvents,
    report: Artifact,
    objectives: Vec<SearchObjective>,
    goal_finding_uuids: Vec<String>,
) -> Result<FinalizeClose, String> {
    match request.disposition {
        Disposition::SearchExhausted => {
            check_search_exhausted_candidates(&registry, !events.is_empty())?;
            check_open_coverage(&registry, &reported_latest_revisions(&registry, &report))?;
            close_search(session, request, &report, goal_finding_uuids)
        }
        Disposition::BudgetExhausted => {
            if session
                .max_dispatches
                .is_none_or(|limit| (events.len() as u64) < limit.get())
            {
                return Err("Runtime dispatch budget has not been exhausted".into());
            }
            close_search(session, request, &report, goal_finding_uuids)
        }
        Disposition::Blocked => {
            if !objectives
                .iter()
                .any(|objective| objective.status == ObjectiveStatus::Blocked)
            {
                return Err("A blocked exit requires an actual blocked OPPLAN objective".into());
            }
            close_search(session, request, &report, goal_finding_uuids)
        }
        Disposition::GoalMet => {
            let reported = reported_latest_revisions(&registry, &report);
            check_goal_met(&objectives, &goal_finding_uuids, &reported)?;
            check_open_coverage(&registry, &reported)?;
            close_search(session, request, &report, goal_finding_uuids)
        }
        Disposition::OperatorStopped => {
            Err("Operator stop is a runtime control, not an agent-declared disposition".into())
        }
    }
}

#[cfg(test)]
fn apply_finalize_search(
    state: &Value,
    args: &Map<String, Value>,
) -> Result<FinalizeClose, String> {
    let request = parse_finalize_args(args)?;
    let (session, registry, events, report, objectives) = shared_finalize_gates(state, &request)?;
    if request.disposition == Disposition::SearchExhausted {
        check_search_exhausted_candidates(&registry, !events.is_empty())?;
        reject_unattested_verified_candidates(&registry)?;
    }
    close_landed_disposition(
        &request,
        session,
        registry,
        events,
        report,
        objectives,
        Vec::new(),
    )
}

fn scope_digest(context: Option<&Value>) -> Option<String> {
    context
        .and_then(|context| {
            context
                .pointer("/configurable/research_scope_digest")
                .or_else(|| context.get("research_scope_digest"))
        })
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

async fn run_finalize_search(
    state: &Value,
    args: &Map<String, Value>,
    backend: &BackendRef,
    runtime: &ToolRuntime,
) -> Result<FinalizeClose, String> {
    let mut cx = BackendCx::new(state, runtime.store(), runtime.ctx.context().cloned());
    finalize_search_with_proof(state, args, backend, &mut cx, runtime.ctx.context()).await
}

async fn finalize_search_with_proof(
    state: &Value,
    args: &Map<String, Value>,
    backend: &BackendRef,
    cx: &mut BackendCx,
    context: Option<&Value>,
) -> Result<FinalizeClose, String> {
    let request = parse_finalize_args(args)?;
    let (session, registry, events, report, objectives) = shared_finalize_gates(state, &request)?;
    let scope = scope_digest(context);
    let goal_finding_uuids =
        qualifying_findings(&registry, backend, cx, &session.run_id, scope.as_deref()).await?;
    if request.disposition == Disposition::SearchExhausted {
        check_search_exhausted_candidates(&registry, !events.is_empty())?;
        require_attested_verified_candidates(
            &registry,
            backend,
            cx,
            &session.run_id,
            scope.as_deref(),
        )
        .await?;
    }
    close_landed_disposition(
        &request,
        session,
        registry,
        events,
        report,
        objectives,
        goal_finding_uuids,
    )
}

fn finalize_update(closed: FinalizeClose, id: &str) -> Result<ToolOutput, Fail> {
    Ok(ToolOutput::Command(Command::new(
        vec![
            (
                "search_state".into(),
                CVal::json(json!(closed.search_state)),
            ),
            ("search_receipt".into(), CVal::json(json!(closed.receipt))),
            (
                "messages".into(),
                CVal::json(json!([
                    quantum_agent_harness::agents::messages::tool_message(
                        json!(closed.receipt),
                        id,
                        None,
                        "success",
                    )
                ])),
            ),
        ],
        Vec::new(),
    )))
}

pub(crate) fn finalize_search_tool(backend: BackendRef) -> ToolRef {
    tool_fn(
        "finalize_search",
        DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["request"],
            "properties": {
                "request": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["disposition", "report_document_uuid", "plan_revision", "reason"],
                    "properties": {
                        "disposition": {
                            "type": "string",
                            "enum": [
                                "goal_met",
                                "budget_exhausted",
                                "search_exhausted",
                                "blocked",
                                "operator_stopped"
                            ]
                        },
                        "report_document_uuid": {"type": "string"},
                        "plan_revision": {"type": "integer"},
                        "reason": {"type": "string"}
                    }
                }
            }
        }),
        move |args, runtime| {
            let backend = backend.clone();
            async move {
                if !session_open(&runtime.state, runtime.ctx.context()) {
                    return Ok(tool_error(
                        "finalize_search unavailable outside an eligible search session",
                        &runtime.tool_call_id,
                    ));
                }
                match run_finalize_search(&runtime.state, &args, &backend, &runtime).await {
                    Ok(closed) => finalize_update(closed, &runtime.tool_call_id),
                    Err(error) => Ok(tool_error(error, &runtime.tool_call_id)),
                }
            }
        },
    )
    .into_ref()
}

#[cfg(test)]
#[path = "attestation.rs"]
mod attestation;

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use serde_json::json;

    use super::*;
    use crate::artifact::{
        ActorContext, ArtifactDraft, ArtifactLink, ArtifactRelation, CommitRequest, DraftUpdate,
        commit, create, update_draft,
    };
    use crate::search::SearchReceipt;

    fn actor() -> ActorContext {
        ActorContext {
            actor: "decepticon".into(),
            role: "decepticon".into(),
            objective_id: None,
        }
    }

    fn draft(
        kind: ArtifactKind,
        title: &str,
        slug: &str,
        metadata: IndexMap<String, Value>,
    ) -> ArtifactDraft {
        ArtifactDraft {
            kind,
            title: title.into(),
            slug: slug.into(),
            body: "Candidate outcome".into(),
            severity: None,
            metadata,
            links: vec![],
        }
    }

    fn status_metadata(status: Value) -> IndexMap<String, Value> {
        let mut metadata = IndexMap::new();
        metadata.insert("status".into(), status);
        metadata
    }

    fn create_and_commit(
        registry: ArtifactRegistry,
        item: ArtifactDraft,
        key: &str,
    ) -> (ArtifactRegistry, Uuid) {
        let registry = create(&registry, item, key).expect("create candidate");
        let uuid = registry
            .artifacts
            .last()
            .expect("created candidate")
            .1
            .document_uuid;
        let registry = commit(
            &registry,
            &CommitRequest {
                document_uuid: uuid,
                expected_revision: 0,
                operation_key: format!("{key}-commit"),
                reason: "Register candidate".into(),
            },
            &actor(),
        )
        .expect("commit candidate");
        (registry, uuid)
    }

    fn committed_status(
        registry: ArtifactRegistry,
        kind: ArtifactKind,
        title: &str,
        slug: &str,
        key: &str,
        status: Option<&str>,
    ) -> (ArtifactRegistry, Uuid) {
        let metadata = status
            .map(|value| status_metadata(json!(value)))
            .unwrap_or_default();
        create_and_commit(registry, draft(kind, title, slug, metadata), key)
    }

    fn request(disposition: &str, report: Uuid) -> Map<String, Value> {
        json!({
            "request": {
                "disposition": disposition,
                "report_document_uuid": report,
                "plan_revision": 0,
                "reason": "The reviewed alternative was refuted"
            }
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    fn with_report(registry: ArtifactRegistry) -> (ArtifactRegistry, Uuid, Artifact) {
        let (registry, uuid) = create_and_commit(
            registry,
            ArtifactDraft {
                kind: ArtifactKind::AssessmentReport,
                title: "Assessment".into(),
                slug: "security-assessment-report".into(),
                body: "No verified goal; alternate path refuted.".into(),
                severity: None,
                metadata: IndexMap::new(),
                links: vec![],
            },
            "report",
        );
        let report = registry.artifacts.get(&uuid.to_string()).unwrap().clone();
        (registry, uuid, report)
    }

    fn closable_registry(registry: ArtifactRegistry) -> (ArtifactRegistry, Uuid) {
        let (mut registry, uuid, _) = with_report(registry);
        registry.materialized = true;
        (registry, uuid)
    }

    fn state_json(registry: &ArtifactRegistry, events: bool) -> Value {
        let mut session = SearchSession::new(
            "search-exhausted-thread".into(),
            "run-1".into(),
            "2026-12-15T00:00:00Z".into(),
        );
        if events {
            session.reviewed_task_ids = vec!["run-1:experiment".into()];
        }
        json!({
            "search_state": serde_json::to_string(&session).unwrap(),
            "search_task_events": if events {
                json!({"run-1:experiment": "OBJ-01", "other:task": "OBJ-99"})
            } else {
                json!({"other:task": "OBJ-99"})
            },
            "plan_revision": 0,
            "objectives": [],
            "artifact_registry": serde_json::to_string(registry).unwrap(),
        })
    }

    fn suffix() -> String {
        format!(
            ". Use edit_artifact to set metadata.status to {TERMINAL_CANDIDATE_STATUS_TEXT} only where the evidence supports that outcome, then commit_artifact each changed document. Review alternative paths before retrying finalize_search."
        )
    }

    #[test]
    fn missing_review_or_hypothesis_uses_python_prereq_message() {
        let mut registry = ArtifactRegistry::default();
        assert_eq!(
            check_search_exhausted_candidates(&registry, true).unwrap_err(),
            MISSING_PREREQUISITES
        );
        registry = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Check alternate path",
            "alternate-path",
            "hypothesis",
            Some("refuted"),
        )
        .0;
        assert_eq!(
            check_search_exhausted_candidates(&registry, false).unwrap_err(),
            MISSING_PREREQUISITES
        );
        let (registry, report) = closable_registry(registry);
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, false),
                &request("search_exhausted", report)
            )
            .unwrap_err(),
            MISSING_PREREQUISITES
        );
    }

    #[test]
    fn missing_status_uncommitted_and_invalid_types_match_python_diagnostics() {
        let mut registry = ArtifactRegistry::default();
        let (next, missing) = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Missing status",
            "missing-status",
            "missing",
            None,
        );
        registry = next;
        let uncommitted_draft = draft(
            ArtifactKind::Hypothesis,
            "No commit yet",
            "no-commit-yet",
            IndexMap::new(),
        );
        registry = create(&registry, uncommitted_draft, "uncommitted").unwrap();
        let uncommitted = registry.artifacts.last().unwrap().1.document_uuid;
        let (next, edited) = committed_status(
            registry,
            ArtifactKind::AttackPlan,
            "Draft still open",
            "draft-still-open",
            "edited",
            Some("refuted"),
        );
        registry = next;
        let mut changed = get_current_draft(&registry, edited);
        changed.body = "Edited after commit".into();
        registry = update_draft(
            &registry,
            DraftUpdate {
                document_uuid: edited,
                expected_draft_version: 1,
                draft: changed,
            },
            &actor(),
        )
        .unwrap();
        let (next, invalid) = create_and_commit(
            registry,
            draft(
                ArtifactKind::Hypothesis,
                "List status",
                "list-status-ok",
                status_metadata(json!(["refuted"])),
            ),
            "invalid",
        );
        registry = next;
        let error = check_search_exhausted_candidates(&registry, true).unwrap_err();
        assert_eq!(
            error,
            format!(
                "Search exhaustion is blocked by 4 candidate document(s): {missing} (metadata.status=missing), {uncommitted} (no committed revision), {edited} (uncommitted draft edits), {invalid} (metadata.status=invalid list){}",
                suffix()
            )
        );
        let (registry, report) = closable_registry(registry);
        let tool_error = apply_finalize_search(
            &state_json(&registry, true),
            &request("search_exhausted", report),
        )
        .unwrap_err();
        assert_eq!(tool_error, error);
    }

    fn get_current_draft(registry: &ArtifactRegistry, uuid: Uuid) -> ArtifactDraft {
        registry
            .artifacts
            .get(&uuid.to_string())
            .unwrap()
            .draft
            .clone()
    }

    #[test]
    fn non_printable_and_bigint_status_match_python_diagnostics() {
        for (status, expected) in [
            (json!("\u{00a0}"), "metadata.status='\\xa0'"),
            (json!("\u{200b}"), "metadata.status='\\u200b'"),
            (json!("\u{2028}"), "metadata.status='\\u2028'"),
            (json!("foo\u{00a0}bar"), "metadata.status='foo\\xa0bar'"),
            (
                serde_json::from_str("1000000000000000000000").unwrap(),
                "metadata.status=invalid int",
            ),
        ] {
            let (registry, uuid) = create_and_commit(
                ArtifactRegistry::default(),
                draft(
                    ArtifactKind::Hypothesis,
                    "Odd status",
                    "odd-status",
                    status_metadata(status),
                ),
                "odd",
            );
            let error = check_search_exhausted_candidates(&registry, true).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "Search exhaustion is blocked by 1 candidate document(s): {uuid} ({expected}){}",
                    suffix()
                )
            );
        }
    }

    #[test]
    fn truncated_string_status_uses_python_repr() {
        let long = "x".repeat(70);
        let (registry, uuid) = create_and_commit(
            ArtifactRegistry::default(),
            draft(
                ArtifactKind::Hypothesis,
                "Long status",
                "long-status-ok",
                status_metadata(json!(long)),
            ),
            "long",
        );
        let truncated = "x".repeat(64);
        let error = check_search_exhausted_candidates(&registry, true).unwrap_err();
        assert_eq!(
            error,
            format!(
                "Search exhaustion is blocked by 1 candidate document(s): {uuid} (metadata.status='{truncated}'...){}",
                suffix()
            )
        );
    }

    #[test]
    fn over_limit_blockers_show_twelve_and_remaining_inspect_hint() {
        let mut registry = ArtifactRegistry::default();
        let mut ids = Vec::new();
        for index in 0..13 {
            let metadata = if index == 0 {
                status_metadata(json!(["refuted"]))
            } else {
                IndexMap::new()
            };
            let (next, uuid) = create_and_commit(
                registry,
                draft(
                    ArtifactKind::Hypothesis,
                    &format!("Candidate {index}"),
                    &format!("candidate-{index}"),
                    metadata,
                ),
                &format!("hypothesis-{index}"),
            );
            registry = next;
            ids.push(uuid);
        }
        let error = check_search_exhausted_candidates(&registry, true).unwrap_err();
        assert!(error.starts_with("Search exhaustion is blocked by 13 candidate document(s): "));
        assert!(error.contains(&format!("{} (metadata.status=invalid list)", ids[0])));
        assert!(error.contains(&format!("{} (metadata.status=missing)", ids[11])));
        assert!(!error.contains(&ids[12].to_string()));
        assert!(error.contains("; 1 more: inspect_artifacts to list them"));
        assert!(error.ends_with(&suffix()[1..]));
        let (registry, report) = closable_registry(registry);
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("search_exhausted", report)
            )
            .unwrap_err(),
            error
        );
    }

    #[test]
    fn refuted_and_blocked_are_accepted_terminal_statuses() {
        let mut registry = ArtifactRegistry::default();
        registry = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Refuted path",
            "refuted-path",
            "refuted",
            Some("refuted"),
        )
        .0;
        registry = committed_status(
            registry,
            ArtifactKind::AttackPlan,
            "Blocked plan",
            "blocked-plan",
            "blocked",
            Some("blocked"),
        )
        .0;
        check_search_exhausted_candidates(&registry, true).expect("terminal statuses accepted");
        let (registry, report_uuid, report) = {
            let (registry, report) = closable_registry(registry);
            let artifact = registry.artifacts.get(&report.to_string()).unwrap().clone();
            (registry, report, artifact)
        };
        let closed = apply_finalize_search(
            &state_json(&registry, true),
            &request("search_exhausted", report_uuid),
        )
        .expect("search_exhausted close writes a receipt");
        let receipt: SearchReceipt = serde_json::from_str(&closed.receipt).unwrap();
        assert_eq!(receipt.disposition, Disposition::SearchExhausted);
        assert_eq!(receipt.goal_finding_uuids, Vec::<String>::new());
        assert_eq!(receipt.report_document_uuid, report_uuid.to_string());
        assert_eq!(
            receipt.report_sha256,
            report.revisions.last().unwrap().markdown_sha256
        );
        let session: SearchSession = serde_json::from_str(&closed.search_state).unwrap();
        assert_eq!(session.status, SearchStatus::Terminal);
        assert_eq!(session.disposition, Some(Disposition::SearchExhausted));
        assert_eq!(session.reason, "The reviewed alternative was refuted");
        let mut padded = request("search_exhausted", report_uuid);
        padded.get_mut("request").unwrap()["reason"] =
            json!("  The reviewed alternative was refuted  ");
        let padded_close = apply_finalize_search(&state_json(&registry, true), &padded)
            .expect("trimmed reason is accepted");
        let padded_receipt: SearchReceipt = serde_json::from_str(&padded_close.receipt).unwrap();
        assert_eq!(
            padded_receipt.reason,
            "  The reviewed alternative was refuted  "
        );
        let padded_session: SearchSession =
            serde_json::from_str(&padded_close.search_state).unwrap();
        assert_eq!(
            padded_session.reason,
            "  The reviewed alternative was refuted  "
        );
    }

    #[test]
    fn independently_verified_fails_closed_without_attestation() {
        let mut registry = ArtifactRegistry::default();
        registry = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Refuted path",
            "refuted-path",
            "refuted",
            Some("refuted"),
        )
        .0;
        let (registry, verified) = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Self asserted",
            "self-asserted",
            "verified",
            Some("independently_verified"),
        );
        check_search_exhausted_candidates(&registry, true)
            .expect("independently_verified is a terminal status");
        let (registry, report) = closable_registry(registry);
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("search_exhausted", report)
            )
            .unwrap_err(),
            independently_verified_requires_attestation(verified)
        );
    }

    #[test]
    fn other_dispositions_fail_closed() {
        let (registry, report) = exhausted_close_fixture();
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("operator_stopped", report)
            )
            .unwrap_err(),
            "Operator stop is a runtime control, not an agent-declared disposition"
        );
    }

    #[test]
    fn operator_stopped_runs_shared_gates_first() {
        let (registry, report) = exhausted_close_fixture();
        let mut stale = state_json(&registry, true);
        stale["plan_revision"] = json!(1);
        let mut session: SearchSession =
            serde_json::from_str(stale["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_plan_revision = 1;
        session.plan_revision = 1;
        stale["search_state"] = json!(serde_json::to_string(&session).unwrap());
        let mut stale_args = request("operator_stopped", report);
        stale_args.get_mut("request").unwrap()["plan_revision"] = json!(0);
        assert_eq!(
            apply_finalize_search(&stale, &stale_args).unwrap_err(),
            "Review current OPPLAN before finalization"
        );

        let mut unreviewed = state_json(&registry, true);
        let mut session: SearchSession =
            serde_json::from_str(unreviewed["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_task_ids.clear();
        unreviewed["search_state"] = json!(serde_json::to_string(&session).unwrap());
        assert_eq!(
            apply_finalize_search(&unreviewed, &request("operator_stopped", report)).unwrap_err(),
            "New specialist results require search review"
        );

        let mut empty_reason = request("operator_stopped", report);
        empty_reason.get_mut("request").unwrap()["reason"] = json!("   ");
        assert_eq!(
            apply_finalize_search(&state_json(&registry, true), &empty_reason).unwrap_err(),
            "An evidence-based stopping reason is required"
        );

        let mut unpublished = registry.clone();
        unpublished.materialized = false;
        assert_eq!(
            apply_finalize_search(
                &state_json(&unpublished, true),
                &request("operator_stopped", report)
            )
            .unwrap_err(),
            "Publish pending document writes before finalizing"
        );
    }

    #[test]
    fn goal_met_reports_python_failed_conditions() {
        let (registry, report) = exhausted_close_fixture();
        assert_eq!(
            apply_finalize_search(&state_json(&registry, true), &request("goal_met", report))
                .unwrap_err(),
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (OPPLAN has no objectives; no qualifying verified High/Critical finding)"
        );

        let completed = with_objectives(
            state_json(&registry, true),
            json!([{"id": "OBJ-01", "status": "completed"}]),
        );
        assert_eq!(
            apply_finalize_search(&completed, &request("goal_met", report)).unwrap_err(),
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (no qualifying verified High/Critical finding)"
        );

        let blocked = with_objectives(
            state_json(&registry, true),
            json!([{"id": "OBJ-01", "status": "blocked"}]),
        );
        assert_eq!(
            apply_finalize_search(&blocked, &request("goal_met", report)).unwrap_err(),
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (no qualifying verified High/Critical finding; OPPLAN still has blocked objective(s))"
        );
    }

    #[test]
    fn goal_met_requires_latest_report_pins() {
        let goals = vec!["finding-a".to_string(), "finding-b".to_string()];
        let reported = HashSet::from(["finding-a".to_string()]);
        let objectives = vec![SearchObjective {
            id: "OBJ-01".into(),
            status: ObjectiveStatus::Completed,
            parent_id: None,
            blocked_by: Vec::new(),
            any_of: Vec::new(),
            required_fact_ids: Vec::new(),
        }];
        assert_eq!(
            check_goal_met(&objectives, &goals, &reported).unwrap_err(),
            "Goal requires verified High/Critical and completed mandatory coverage; unresolved work is not success (assessment report does not pin latest revision of qualifying finding(s): finding-b)"
        );
        let reported = HashSet::from(["finding-a".to_string(), "finding-b".to_string()]);
        check_goal_met(&objectives, &goals, &reported).expect("pinned qualifying findings close");
    }

    fn open_coverage(registry: ArtifactRegistry, key: &str) -> (ArtifactRegistry, Uuid) {
        let mut metadata = IndexMap::new();
        metadata.insert(
            "coverage".into(),
            json!({"surface": "/admin", "risk_area": "authz", "outcome": "needs_follow_up"}),
        );
        create_and_commit(
            registry,
            draft(
                ArtifactKind::InfoEntry,
                "Admin authorization",
                key,
                metadata,
            ),
            key,
        )
    }

    fn link_from_report(
        registry: &ArtifactRegistry,
        report: Uuid,
        targets: &[Uuid],
    ) -> ArtifactRegistry {
        let mut changed = get_current_draft(registry, report);
        changed.links = targets
            .iter()
            .map(|uuid| {
                let target = get_artifact(registry, *uuid).unwrap();
                ArtifactLink {
                    relation: ArtifactRelation::Reports,
                    document_uuid: *uuid,
                    revision: Some(target.revision()),
                    content_hash: target.content_hash().map(str::to_owned),
                }
            })
            .collect();
        let current = get_artifact(registry, report).unwrap();
        let (version, revision) = (current.draft_version, current.revision());
        let registry = update_draft(
            registry,
            DraftUpdate {
                document_uuid: report,
                expected_draft_version: version,
                draft: changed,
            },
            &actor(),
        )
        .unwrap();
        let mut registry = commit(
            &registry,
            &CommitRequest {
                document_uuid: report,
                expected_revision: revision,
                operation_key: format!("link-{version}"),
                reason: "Link open coverage".into(),
            },
            &actor(),
        )
        .unwrap();
        registry.materialized = true;
        registry
    }

    #[test]
    fn exhausted_search_must_report_open_coverage() {
        let (registry, report) = exhausted_close_fixture();
        let (mut registry, open) = open_coverage(registry, "admin-authorization");
        registry.materialized = true;
        let close = |registry: &ArtifactRegistry| {
            apply_finalize_search(
                &state_json(registry, true),
                &request("search_exhausted", report),
            )
        };
        let omitted = |problem: &str| {
            format!(
                "The assessment report omits 1 coverage entry(ies) that need follow-up: INFO-01 {open} ({problem}). Finish the test and update the entry, or link its latest committed revision from the report. Commit the changes, then retry finalize_search."
            )
        };
        assert_eq!(
            close(&registry).unwrap_err(),
            omitted("latest revision not linked")
        );

        let linked = link_from_report(&registry, report, &[open]);
        close(&linked).expect("a reported gap closes");

        // A resolved draft does not count until it is committed.
        let mut resolved = get_current_draft(&linked, open);
        resolved.metadata["coverage"]["outcome"] = json!("no_issue_found");
        let mut edited = update_draft(
            &linked,
            DraftUpdate {
                document_uuid: open,
                expected_draft_version: 1,
                draft: resolved,
            },
            &actor(),
        )
        .unwrap();
        edited.materialized = true;
        assert_eq!(close(&edited).unwrap_err(), omitted("uncommitted"));
        let mut committed = commit(
            &edited,
            &CommitRequest {
                document_uuid: open,
                expected_revision: 1,
                operation_key: "resolve".into(),
                reason: "Tested".into(),
            },
            &actor(),
        )
        .unwrap();
        committed.materialized = true;
        close(&committed).expect("finished coverage needs no link");
    }

    #[test]
    fn open_coverage_list_is_bounded() {
        let mut registry = ArtifactRegistry::default();
        for index in 0..14 {
            registry = open_coverage(registry, &format!("surface-{index}")).0;
        }
        let error = check_open_coverage(&registry, &HashSet::new()).unwrap_err();
        assert!(error.contains("omits 14 coverage"), "{error}");
        assert!(
            error.contains("INFO-12 ") && !error.contains("INFO-13 "),
            "{error}"
        );
        assert!(
            error.contains("; 2 more: inspect_artifacts to list them"),
            "{error}"
        );
    }

    #[test]
    fn goal_met_reports_open_coverage_and_blocked_exit_does_not_need_it() {
        let (registry, report) = exhausted_close_fixture();
        let goal = registry
            .artifacts
            .values()
            .find(|item| item.draft.kind == ArtifactKind::Hypothesis)
            .unwrap()
            .document_uuid;
        let (registry, open) = open_coverage(registry, "admin-authorization");
        let close = |registry: &ArtifactRegistry, disposition: &str, status: &str| {
            let state = with_objectives(
                state_json(registry, true),
                json!([{"id": "OBJ-01", "status": status}]),
            );
            let request = parse_finalize_args(&request(disposition, report)).unwrap();
            let (session, registry, events, report, objectives) =
                shared_finalize_gates(&state, &request).unwrap();
            close_landed_disposition(
                &request,
                session,
                registry,
                events,
                report,
                objectives,
                vec![goal.to_string()],
            )
        };
        let registry = link_from_report(&registry, report, &[goal]);
        let error = close(&registry, "goal_met", "completed").unwrap_err();
        assert!(error.contains(&open.to_string()), "{error}");
        close(&registry, "blocked", "blocked")
            .expect("a blocked exit already says it is incomplete");
        let registry = link_from_report(&registry, report, &[goal, open]);
        close(&registry, "goal_met", "completed").expect("the report discloses the gap");
    }

    #[test]
    fn non_candidate_kinds_are_ignored() {
        let mut registry = ArtifactRegistry::default();
        registry = committed_status(
            registry,
            ArtifactKind::Hypothesis,
            "Refuted path",
            "refuted-path",
            "refuted",
            Some("refuted"),
        )
        .0;
        registry = create_and_commit(
            registry,
            ArtifactDraft {
                kind: ArtifactKind::Finding,
                title: "Open finding".into(),
                slug: "open-finding".into(),
                body: "Not a search candidate.".into(),
                severity: Some(crate::artifact::Severity::High),
                metadata: IndexMap::new(),
                links: vec![],
            },
            "finding",
        )
        .0;
        check_search_exhausted_candidates(&registry, true).expect("findings are not candidates");
    }

    fn exhausted_close_fixture() -> (ArtifactRegistry, Uuid) {
        let registry = committed_status(
            ArtifactRegistry::default(),
            ArtifactKind::Hypothesis,
            "Refuted path",
            "refuted-path",
            "refuted",
            Some("refuted"),
        )
        .0;
        closable_registry(registry)
    }

    #[test]
    fn stale_request_revision_fails_when_live_and_reviewed_match() {
        let (registry, report) = exhausted_close_fixture();
        let mut state = state_json(&registry, true);
        state["plan_revision"] = json!(1);
        let mut session: SearchSession =
            serde_json::from_str(state["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_plan_revision = 1;
        session.plan_revision = 1;
        state["search_state"] = json!(serde_json::to_string(&session).unwrap());
        let mut args = request("search_exhausted", report);
        args.get_mut("request").unwrap()["plan_revision"] = json!(0);
        assert_eq!(
            apply_finalize_search(&state, &args).unwrap_err(),
            "Review current OPPLAN before finalization"
        );
    }

    #[test]
    fn shared_gates_fail_closed_before_candidate_checks() {
        let (registry, report) = exhausted_close_fixture();
        let mut unreviewed = state_json(&registry, true);
        let mut session: SearchSession =
            serde_json::from_str(unreviewed["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_task_ids.clear();
        unreviewed["search_state"] = json!(serde_json::to_string(&session).unwrap());
        assert_eq!(
            apply_finalize_search(&unreviewed, &request("search_exhausted", report)).unwrap_err(),
            "New specialist results require search review"
        );

        let mut pending = state_json(&registry, true);
        pending["objectives"] = json!([{"id":"OBJ-01","status":"pending"}]);
        assert_eq!(
            apply_finalize_search(&pending, &request("search_exhausted", report)).unwrap_err(),
            "Reconcile all pending/active objectives before closing"
        );

        let mut blocked = state_json(&registry, true);
        blocked["objectives"] = json!([{"id":"OBJ-01","status":"blocked"}]);
        apply_finalize_search(&blocked, &request("search_exhausted", report))
            .expect("blocked objectives stay allowed");

        let mut empty_reason = request("search_exhausted", report);
        empty_reason.get_mut("request").unwrap()["reason"] = json!("   ");
        assert_eq!(
            apply_finalize_search(&state_json(&registry, true), &empty_reason).unwrap_err(),
            "An evidence-based stopping reason is required"
        );

        let mut unpublished = registry.clone();
        unpublished.materialized = false;
        assert_eq!(
            apply_finalize_search(
                &state_json(&unpublished, true),
                &request("search_exhausted", report)
            )
            .unwrap_err(),
            "Publish pending document writes before finalizing"
        );
    }

    #[test]
    fn report_gates_require_committed_pinned_assessment() {
        let (registry, report_uuid) = exhausted_close_fixture();
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("search_exhausted", Uuid::nil())
            )
            .unwrap_err(),
            format!("Unknown document UUID: {}", Uuid::nil())
        );

        let hypothesis = registry
            .artifacts
            .values()
            .find(|item| item.draft.kind == ArtifactKind::Hypothesis)
            .unwrap()
            .document_uuid;
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("search_exhausted", hypothesis)
            )
            .unwrap_err(),
            "Commit the single assessment report before finalizing"
        );

        let mut edited = registry.clone();
        let mut draft = edited
            .artifacts
            .get(&report_uuid.to_string())
            .unwrap()
            .draft
            .clone();
        draft.body = "Edited after commit".into();
        edited = update_draft(
            &edited,
            DraftUpdate {
                document_uuid: report_uuid,
                expected_draft_version: 1,
                draft,
            },
            &actor(),
        )
        .unwrap();
        edited.materialized = true;
        assert_eq!(
            apply_finalize_search(
                &state_json(&edited, true),
                &request("search_exhausted", report_uuid)
            )
            .unwrap_err(),
            "Report has uncommitted draft edits"
        );

        let hypothesis_item = registry
            .artifacts
            .values()
            .find(|item| item.draft.kind == ArtifactKind::Hypothesis)
            .unwrap();
        let (unpinned, unpinned_uuid) = create_and_commit(
            {
                let mut without_report = registry.clone();
                without_report
                    .artifacts
                    .shift_remove(&report_uuid.to_string());
                without_report
            },
            ArtifactDraft {
                kind: ArtifactKind::AssessmentReport,
                title: "Assessment".into(),
                slug: "security-assessment-report".into(),
                body: "Unpinned report link.".into(),
                severity: None,
                metadata: IndexMap::new(),
                links: vec![ArtifactLink {
                    relation: ArtifactRelation::Reports,
                    document_uuid: hypothesis_item.document_uuid,
                    revision: None,
                    content_hash: None,
                }],
            },
            "unpinned-report",
        );
        let mut unpinned = unpinned;
        unpinned.materialized = true;
        assert_eq!(
            apply_finalize_search(
                &state_json(&unpinned, true),
                &request("search_exhausted", unpinned_uuid)
            )
            .unwrap_err(),
            "Final report references must pin UUID, revision and hash"
        );
    }

    fn with_max_dispatches(mut state: Value, limit: Option<u64>) -> Value {
        let mut session: SearchSession =
            serde_json::from_str(state["search_state"].as_str().unwrap()).unwrap();
        session.max_dispatches = limit.and_then(std::num::NonZeroU64::new);
        state["search_state"] = json!(serde_json::to_string(&session).unwrap());
        state
    }

    #[test]
    fn budget_exhausted_writes_receipt_when_current_run_count_meets_limit() {
        let (registry, report_uuid, report) = {
            let (registry, report) = closable_registry(ArtifactRegistry::default());
            let artifact = registry.artifacts.get(&report.to_string()).unwrap().clone();
            (registry, report, artifact)
        };
        let state = with_max_dispatches(state_json(&registry, true), Some(1));
        let closed = apply_finalize_search(&state, &request("budget_exhausted", report_uuid))
            .expect("equal current-run count closes the search");
        let receipt: SearchReceipt = serde_json::from_str(&closed.receipt).unwrap();
        assert_eq!(receipt.disposition, Disposition::BudgetExhausted);
        assert_eq!(receipt.goal_finding_uuids, Vec::<String>::new());
        assert_eq!(receipt.reason, "The reviewed alternative was refuted");
        assert_eq!(receipt.report_document_uuid, report_uuid.to_string());
        assert_eq!(
            receipt.report_sha256,
            report.revisions.last().unwrap().markdown_sha256
        );
        let session: SearchSession = serde_json::from_str(&closed.search_state).unwrap();
        assert_eq!(session.status, SearchStatus::Terminal);
        assert_eq!(session.disposition, Some(Disposition::BudgetExhausted));
    }

    #[test]
    fn budget_exhausted_fails_when_unset_or_below_limit() {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        assert_eq!(
            apply_finalize_search(
                &state_json(&registry, true),
                &request("budget_exhausted", report)
            )
            .unwrap_err(),
            "Runtime dispatch budget has not been exhausted"
        );
        assert_eq!(
            apply_finalize_search(
                &with_max_dispatches(state_json(&registry, true), Some(2)),
                &request("budget_exhausted", report)
            )
            .unwrap_err(),
            "Runtime dispatch budget has not been exhausted"
        );
        let mut other_run_only = with_max_dispatches(state_json(&registry, false), Some(1));
        other_run_only["search_task_events"] = json!({"other:task": "OBJ-99"});
        assert_eq!(
            apply_finalize_search(&other_run_only, &request("budget_exhausted", report))
                .unwrap_err(),
            "Runtime dispatch budget has not been exhausted"
        );
    }

    #[test]
    fn budget_exhausted_allows_unresolved_hypothesis() {
        let registry = committed_status(
            ArtifactRegistry::default(),
            ArtifactKind::Hypothesis,
            "Open path",
            "open-path",
            "open",
            None,
        )
        .0;
        let (registry, report) = closable_registry(registry);
        apply_finalize_search(
            &with_max_dispatches(state_json(&registry, true), Some(1)),
            &request("budget_exhausted", report),
        )
        .expect("unresolved candidate status does not block budget_exhausted");
    }

    #[test]
    fn budget_exhausted_runs_shared_gates_first() {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        let mut stale = state_json(&registry, true);
        stale["plan_revision"] = json!(1);
        let mut session: SearchSession =
            serde_json::from_str(stale["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_plan_revision = 1;
        session.plan_revision = 1;
        stale["search_state"] = json!(serde_json::to_string(&session).unwrap());
        let mut args = request("budget_exhausted", report);
        args.get_mut("request").unwrap()["plan_revision"] = json!(0);
        assert_eq!(
            apply_finalize_search(&stale, &args).unwrap_err(),
            "Review current OPPLAN before finalization"
        );

        let mut unreviewed = state_json(&registry, true);
        let mut session: SearchSession =
            serde_json::from_str(unreviewed["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_task_ids.clear();
        unreviewed["search_state"] = json!(serde_json::to_string(&session).unwrap());
        assert_eq!(
            apply_finalize_search(&unreviewed, &request("budget_exhausted", report)).unwrap_err(),
            "New specialist results require search review"
        );
    }

    fn blocked_close_fixture() -> (ArtifactRegistry, Uuid, Artifact) {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        let artifact = registry.artifacts.get(&report.to_string()).unwrap().clone();
        (registry, report, artifact)
    }

    fn with_objectives(mut state: Value, objectives: Value) -> Value {
        state["objectives"] = objectives;
        state
    }

    #[test]
    fn blocked_writes_receipt_when_an_objective_is_blocked() {
        let (registry, report_uuid, report) = blocked_close_fixture();
        let state = with_objectives(
            state_json(&registry, true),
            json!([
                {"id": "OBJ-01", "status": "completed"},
                {"id": "OBJ-02", "status": "blocked"}
            ]),
        );
        let closed = apply_finalize_search(&state, &request("blocked", report_uuid))
            .expect("a blocked OPPLAN objective closes the search");
        let receipt: SearchReceipt = serde_json::from_str(&closed.receipt).unwrap();
        assert_eq!(receipt.schema_version, Default::default());
        assert_eq!(receipt.disposition, Disposition::Blocked);
        assert_eq!(receipt.goal_finding_uuids, Vec::<String>::new());
        assert_eq!(receipt.reason, "The reviewed alternative was refuted");
        assert_eq!(receipt.report_document_uuid, report_uuid.to_string());
        assert_eq!(
            receipt.report_sha256,
            report.revisions.last().unwrap().markdown_sha256
        );
        let session: SearchSession = serde_json::from_str(&closed.search_state).unwrap();
        assert_eq!(session.status, SearchStatus::Terminal);
        assert_eq!(session.disposition, Some(Disposition::Blocked));
        let mut padded = request("blocked", report_uuid);
        padded.get_mut("request").unwrap()["reason"] =
            json!("  The reviewed alternative was refuted  ");
        let padded_close =
            apply_finalize_search(&state, &padded).expect("trimmed reason is accepted");
        let padded_receipt: SearchReceipt = serde_json::from_str(&padded_close.receipt).unwrap();
        assert_eq!(
            padded_receipt.reason,
            "  The reviewed alternative was refuted  "
        );
    }

    #[test]
    fn blocked_fails_without_a_blocked_objective() {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        for objectives in [
            json!([]),
            json!([{"id": "OBJ-01", "status": "completed"}]),
            json!([{"id": "OBJ-01", "status": "cancelled"}]),
            json!([
                {"id": "OBJ-01", "status": "completed"},
                {"id": "OBJ-02", "status": "cancelled"}
            ]),
        ] {
            assert_eq!(
                apply_finalize_search(
                    &with_objectives(state_json(&registry, true), objectives),
                    &request("blocked", report)
                )
                .unwrap_err(),
                "A blocked exit requires an actual blocked OPPLAN objective"
            );
        }
        let registry = committed_status(
            ArtifactRegistry::default(),
            ArtifactKind::Hypothesis,
            "Blocked path",
            "blocked-path",
            "blocked-candidate",
            Some("blocked"),
        )
        .0;
        let (registry, report) = closable_registry(registry);
        assert_eq!(
            apply_finalize_search(
                &with_objectives(
                    state_json(&registry, true),
                    json!([{"id": "OBJ-01", "status": "completed"}])
                ),
                &request("blocked", report)
            )
            .unwrap_err(),
            "A blocked exit requires an actual blocked OPPLAN objective"
        );
    }

    #[test]
    fn blocked_pending_or_in_progress_fails_shared_gate_first() {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        for objectives in [
            json!([{"id": "OBJ-01", "status": "pending"}]),
            json!([{"id": "OBJ-01", "status": "in-progress"}]),
            json!([
                {"id": "OBJ-01", "status": "pending"},
                {"id": "OBJ-02", "status": "blocked"}
            ]),
            json!([
                {"id": "OBJ-01", "status": "in-progress"},
                {"id": "OBJ-02", "status": "blocked"}
            ]),
        ] {
            assert_eq!(
                apply_finalize_search(
                    &with_objectives(state_json(&registry, true), objectives),
                    &request("blocked", report)
                )
                .unwrap_err(),
                "Reconcile all pending/active objectives before closing"
            );
        }
    }

    #[test]
    fn blocked_allows_unresolved_hypothesis() {
        let registry = committed_status(
            ArtifactRegistry::default(),
            ArtifactKind::Hypothesis,
            "Open path",
            "open-path",
            "open",
            None,
        )
        .0;
        let (registry, report) = closable_registry(registry);
        apply_finalize_search(
            &with_objectives(
                state_json(&registry, true),
                json!([{"id": "OBJ-01", "status": "blocked"}]),
            ),
            &request("blocked", report),
        )
        .expect("unresolved candidate status does not block a blocked close");
    }

    #[test]
    fn blocked_runs_shared_gates_first() {
        let (registry, report) = closable_registry(ArtifactRegistry::default());
        let mut stale = with_objectives(
            state_json(&registry, true),
            json!([{"id": "OBJ-01", "status": "completed"}]),
        );
        stale["plan_revision"] = json!(1);
        let mut session: SearchSession =
            serde_json::from_str(stale["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_plan_revision = 1;
        session.plan_revision = 1;
        stale["search_state"] = json!(serde_json::to_string(&session).unwrap());
        let mut args = request("blocked", report);
        args.get_mut("request").unwrap()["plan_revision"] = json!(0);
        assert_eq!(
            apply_finalize_search(&stale, &args).unwrap_err(),
            "Review current OPPLAN before finalization"
        );

        let mut unreviewed = with_objectives(
            state_json(&registry, true),
            json!([{"id": "OBJ-01", "status": "blocked"}]),
        );
        let mut session: SearchSession =
            serde_json::from_str(unreviewed["search_state"].as_str().unwrap()).unwrap();
        session.reviewed_task_ids.clear();
        unreviewed["search_state"] = json!(serde_json::to_string(&session).unwrap());
        assert_eq!(
            apply_finalize_search(&unreviewed, &request("blocked", report)).unwrap_err(),
            "New specialist results require search review"
        );

        let mut empty_reason = request("blocked", report);
        empty_reason.get_mut("request").unwrap()["reason"] = json!("   ");
        assert_eq!(
            apply_finalize_search(
                &with_objectives(
                    state_json(&registry, true),
                    json!([{"id": "OBJ-01", "status": "blocked"}])
                ),
                &empty_reason
            )
            .unwrap_err(),
            "An evidence-based stopping reason is required"
        );

        let mut unpublished = registry.clone();
        unpublished.materialized = false;
        assert_eq!(
            apply_finalize_search(
                &with_objectives(
                    state_json(&unpublished, true),
                    json!([{"id": "OBJ-01", "status": "blocked"}])
                ),
                &request("blocked", report)
            )
            .unwrap_err(),
            "Publish pending document writes before finalizing"
        );

        let mut invalid = with_objectives(
            state_json(&registry, true),
            json!([{"id": "OBJ-01", "status": "blocked"}]),
        );
        invalid["objectives"] = json!("nope");
        assert!(
            apply_finalize_search(&invalid, &request("blocked", report))
                .unwrap_err()
                .starts_with("invalid objectives:")
        );
    }
}
