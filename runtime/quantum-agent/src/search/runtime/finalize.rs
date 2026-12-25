use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};
use uuid::Uuid;

use super::{inspection_enabled, inspection_registry};
use crate::artifact::{Artifact, ArtifactKind, ArtifactRegistry};
use crate::search::{
    Disposition, SearchEvents, SearchSession, TERMINAL_CANDIDATE_STATUS_TEXT,
    TERMINAL_CANDIDATE_STATUSES, current_events, independently_verified_requires_attestation,
};

const MAX_EXHAUSTION_BLOCKERS: usize = 12;
const MISSING_PREREQUISITES: &str = "Search exhaustion requires a reviewed specialist result and at least one registered hypothesis";
const RECEIPT_UNAVAILABLE: &str = "finalize_search receipt writing is not yet available";
const DESCRIPTION: &str = "Finalize a search with an explicit disposition and committed assessment-report UUID. Requires reconciled OPPLAN, reviewed specialist returns, matching revision and preserved report snapshot. goal_met requires independently verified High/Critical; negatives or report existence never satisfy it. search_exhausted requires every hypothesis and attack plan to be committed with metadata.status set to refuted, blocked, or independently_verified.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalizeSearchRequest {
    disposition: Disposition,
    // Parsed to match Python's request shape; unused until receipt writing exists.
    #[allow(dead_code)]
    report_document_uuid: Uuid,
    #[allow(dead_code)]
    plan_revision: i64,
    #[allow(dead_code)]
    reason: String,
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

/// Python `search_exhausted` candidate-status contract, including the
/// independently_verified fail-closed because this runtime has no verifier
/// attestation path.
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
    let candidates: Vec<&Artifact> = registry
        .artifacts
        .values()
        .filter(|item| is_candidate(item))
        .collect();
    let unresolved: Vec<String> = candidates
        .iter()
        .filter_map(|item| {
            candidate_status_problem(item)
                .map(|problem| format!("{} ({problem})", item.document_uuid))
        })
        .collect();
    if !unresolved.is_empty() {
        return Err(exhaustion_blocked_message(&unresolved));
    }
    for item in candidates {
        let status = item
            .revisions
            .last()
            .and_then(|revision| revision.draft.metadata.get("status"))
            .and_then(Value::as_str);
        if status == Some("independently_verified") {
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

fn disposition_name(disposition: Disposition) -> &'static str {
    match disposition {
        Disposition::GoalMet => "goal_met",
        Disposition::BudgetExhausted => "budget_exhausted",
        Disposition::SearchExhausted => "search_exhausted",
        Disposition::Blocked => "blocked",
        Disposition::OperatorStopped => "operator_stopped",
    }
}

fn apply_finalize_search(state: &Value, args: &Map<String, Value>) -> Result<(), String> {
    let parsed: FinalizeArgs = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid finalize_search arguments: {error}"))?;
    match parsed.request.disposition {
        Disposition::SearchExhausted => {
            let registry = inspection_registry(state)?;
            let session = load_session(state)?;
            let events = current_events(&session, &load_events(state)?);
            check_search_exhausted_candidates(&registry, !events.is_empty())
        }
        other => Err(format!(
            "finalize_search disposition '{}' is not yet available",
            disposition_name(other)
        )),
    }
}

pub(crate) fn finalize_search_tool() -> ToolRef {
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
        |args, runtime| async move {
            if !session_open(&runtime.state, runtime.ctx.context()) {
                return Ok(tool_error(
                    "finalize_search unavailable outside an eligible search session",
                    &runtime.tool_call_id,
                ));
            }
            let message = match apply_finalize_search(&runtime.state, &args) {
                Ok(()) => RECEIPT_UNAVAILABLE.to_owned(),
                Err(error) => error,
            };
            Ok::<_, Fail>(tool_error(message, &runtime.tool_call_id))
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use serde_json::json;

    use super::*;
    use crate::artifact::{
        ActorContext, ArtifactDraft, CommitRequest, DraftUpdate, commit, create, update_draft,
    };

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

    fn request(disposition: &str) -> Map<String, Value> {
        json!({
            "request": {
                "disposition": disposition,
                "report_document_uuid": "00000000-0000-4000-8000-000000000099",
                "plan_revision": 0,
                "reason": "The reviewed alternative was refuted"
            }
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    fn state_json(registry: &ArtifactRegistry, events: bool) -> Value {
        let session = SearchSession::new(
            "search-exhausted-thread".into(),
            "run-1".into(),
            "2026-12-15T00:00:00Z".into(),
        );
        json!({
            "search_state": serde_json::to_string(&session).unwrap(),
            "search_task_events": if events {
                json!({"run-1:experiment": "OBJ-01"})
            } else {
                json!({})
            },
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
        assert_eq!(
            apply_finalize_search(&state_json(&registry, false), &request("search_exhausted"))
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
        let tool_error =
            apply_finalize_search(&state_json(&registry, true), &request("search_exhausted"))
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
        assert_eq!(
            apply_finalize_search(&state_json(&registry, true), &request("search_exhausted"))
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
        apply_finalize_search(&state_json(&registry, true), &request("search_exhausted"))
            .expect("search_exhausted candidate check passes");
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
        assert_eq!(
            check_search_exhausted_candidates(&registry, true).unwrap_err(),
            independently_verified_requires_attestation(verified)
        );
    }

    #[test]
    fn other_dispositions_fail_closed() {
        let (registry, _) = committed_status(
            ArtifactRegistry::default(),
            ArtifactKind::Hypothesis,
            "Refuted path",
            "refuted-path",
            "refuted",
            Some("refuted"),
        );
        for disposition in [
            "goal_met",
            "budget_exhausted",
            "blocked",
            "operator_stopped",
        ] {
            assert_eq!(
                apply_finalize_search(&state_json(&registry, true), &request(disposition))
                    .unwrap_err(),
                format!("finalize_search disposition '{disposition}' is not yet available")
            );
        }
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
}
