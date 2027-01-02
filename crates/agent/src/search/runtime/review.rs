use quantum_agent_harness::prelude::{CVal, Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent::types::Command;
use quantum_agent_harness::quantum_agent_llm::tool::ToolOutput;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::inspection_enabled;
use crate::search::{
    SearchEvents, SearchFact, SearchObjective, SearchSession, ready_objectives, review_plan,
};

const DESCRIPTION: &str = "After each specialist return, review recon, committed HYP/AP/PATH UUID documents, negative results and capabilities. Commit a revised OPPLAN first when new work is needed, then acknowledge this review using its current revision and next executable objective. Explain the new discriminating experiment or why exploration is exhausted.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewSearchRequest {
    plan_revision: i64,
    rationale: String,
    #[serde(default)]
    next_objective_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewArgs {
    request: ReviewSearchRequest,
}

#[derive(Debug)]
struct ReviewApplied {
    search_state: String,
    last_review: String,
    message: String,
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

fn load_session(state: &Value) -> Result<SearchSession, String> {
    match state.get("search_state") {
        Some(Value::String(raw)) => {
            serde_json::from_str(raw).map_err(|error| format!("invalid search session: {error}"))
        }
        _ => Err("invalid search session checkpoint".into()),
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

fn load_facts(state: &Value) -> Result<Vec<SearchFact>, String> {
    match state.get("plan_facts") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid plan facts: {error}")),
    }
}

fn load_events(state: &Value) -> Result<SearchEvents, String> {
    match state.get("search_task_events") {
        None | Some(Value::Null) => Ok(SearchEvents::default()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid search task events: {error}")),
    }
}

fn apply_review_search(state: &Value, args: &Map<String, Value>) -> Result<ReviewApplied, String> {
    let parsed: ReviewArgs = serde_json::from_value(Value::Object(args.clone()))
        .map_err(|error| format!("Invalid review_search arguments: {error}"))?;
    let ReviewSearchRequest {
        plan_revision,
        rationale,
        next_objective_id,
    } = parsed.request;
    let session = load_session(state)?;
    if current_plan_revision(state) != Some(plan_revision) {
        return Err("Review requires the current OPPLAN revision".into());
    }
    if rationale.trim().is_empty() {
        return Err("Record evidence-based replanning rationale".into());
    }
    let objectives = load_objectives(state)?;
    let facts = load_facts(state)?;
    let ready = ready_objectives(&objectives, &facts);
    if next_objective_id
        .as_ref()
        .is_some_and(|id| !ready.iter().any(|ready_id| ready_id == id))
    {
        return Err("Next objective must be a current status-ready OPPLAN leaf".into());
    }
    if !ready.is_empty() && next_objective_id.is_none() {
        return Err("Select the next executable objective while work remains".into());
    }
    let reviewed = review_plan(&session, &load_events(state)?, plan_revision)
        .map_err(|error| error.to_string())?;
    let search_state = serde_json::to_string(&reviewed).map_err(|error| error.to_string())?;
    let next = next_objective_id
        .as_deref()
        .unwrap_or("evaluate explicit stop");
    Ok(ReviewApplied {
        search_state,
        last_review: rationale,
        message: format!("Search reviewed at OPPLAN revision {plan_revision}. Next: {next}"),
    })
}

fn review_update(applied: ReviewApplied, id: &str) -> Result<ToolOutput, Fail> {
    Ok(ToolOutput::Command(Command::new(
        vec![
            (
                "search_state".into(),
                CVal::json(json!(applied.search_state)),
            ),
            (
                "search_last_review".into(),
                CVal::json(json!(applied.last_review)),
            ),
            (
                "messages".into(),
                CVal::json(json!([
                    quantum_agent_harness::agents::messages::tool_message(
                        json!(applied.message),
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

pub(crate) fn review_search_tool() -> ToolRef {
    tool_fn(
        "review_search",
        DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["request"],
            "properties": {
                "request": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["plan_revision", "rationale"],
                    "properties": {
                        "plan_revision": {"type": "integer"},
                        "rationale": {"type": "string"},
                        "next_objective_id": {"type": ["string", "null"]}
                    }
                }
            }
        }),
        |args, runtime| async move {
            if !session_open(&runtime.state, runtime.ctx.context()) {
                return Ok(tool_error(
                    "review_search unavailable outside an eligible search session",
                    &runtime.tool_call_id,
                ));
            }
            match apply_review_search(&runtime.state, &args) {
                Ok(applied) => review_update(applied, &runtime.tool_call_id),
                Err(error) => Ok(tool_error(error, &runtime.tool_call_id)),
            }
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::SearchSession;

    fn session_json() -> String {
        serde_json::to_string(&SearchSession::new(
            "thread-1".into(),
            "run-1".into(),
            "2026-12-26T00:00:00Z".into(),
        ))
        .unwrap()
    }

    fn request(plan_revision: i64, rationale: &str, next: Option<&str>) -> Map<String, Value> {
        let mut body = json!({
            "plan_revision": plan_revision,
            "rationale": rationale,
        });
        if let Some(next) = next {
            body["next_objective_id"] = json!(next);
        }
        json!({"request": body}).as_object().unwrap().clone()
    }

    fn state(plan_revision: i64, objectives: Value, facts: Value, events: Value) -> Value {
        json!({
            "search_state": session_json(),
            "plan_revision": plan_revision,
            "objectives": objectives,
            "plan_facts": facts,
            "search_task_events": events,
        })
    }

    #[test]
    fn review_writes_current_run_tasks_and_plan_revision() {
        let applied = apply_review_search(
            &state(
                0,
                json!([]),
                json!([]),
                json!({"run-1:experiment": "OBJ-01", "other:task": "skip"}),
            ),
            &request(0, "No remaining work after the returned experiment.", None),
        )
        .unwrap();
        let reviewed: SearchSession = serde_json::from_str(&applied.search_state).unwrap();
        assert_eq!(reviewed.reviewed_plan_revision, 0);
        assert_eq!(reviewed.reviewed_task_ids, vec!["run-1:experiment"]);
        assert_eq!(reviewed.plan_revision, 0);
        assert_eq!(reviewed.final_attempts, 0);
        assert_eq!(
            applied.last_review,
            "No remaining work after the returned experiment."
        );
        assert_eq!(
            applied.message,
            "Search reviewed at OPPLAN revision 0. Next: evaluate explicit stop"
        );
    }

    #[test]
    fn review_requires_ready_next_objective_and_current_revision() {
        let objectives = json!([{"id": "OBJ-01", "status": "pending"}]);
        let seeded = state(1, objectives, json!([]), json!({}));
        assert_eq!(
            apply_review_search(
                &seeded,
                &request(0, "Need the current revision.", Some("OBJ-01"))
            )
            .unwrap_err(),
            "Review requires the current OPPLAN revision"
        );
        assert_eq!(
            apply_review_search(&seeded, &request(1, "   ", Some("OBJ-01"))).unwrap_err(),
            "Record evidence-based replanning rationale"
        );
        assert_eq!(
            apply_review_search(&seeded, &request(1, "Continue recon.", None)).unwrap_err(),
            "Select the next executable objective while work remains"
        );
        assert_eq!(
            apply_review_search(&seeded, &request(1, "Continue recon.", Some("OBJ-missing")))
                .unwrap_err(),
            "Next objective must be a current status-ready OPPLAN leaf"
        );
        let mut extra = request(1, "Continue recon.", Some("OBJ-01"));
        extra
            .get_mut("request")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("actor".into(), json!("model"));
        assert!(
            apply_review_search(&seeded, &extra)
                .unwrap_err()
                .contains("Invalid review_search arguments")
        );
        let applied =
            apply_review_search(&seeded, &request(1, "Continue recon.", Some("OBJ-01"))).unwrap();
        let reviewed: SearchSession = serde_json::from_str(&applied.search_state).unwrap();
        assert_eq!(reviewed.reviewed_plan_revision, 1);
        assert_eq!(
            applied.message,
            "Search reviewed at OPPLAN revision 1. Next: OBJ-01"
        );
    }

    #[test]
    fn review_rejects_older_opplan_after_a_prior_review() {
        let mut session = SearchSession::new(
            "thread-1".into(),
            "run-1".into(),
            "2026-12-26T00:00:00Z".into(),
        );
        session.reviewed_plan_revision = 2;
        let seeded = json!({
            "search_state": serde_json::to_string(&session).unwrap(),
            "plan_revision": 1,
            "objectives": [],
            "plan_facts": [],
        });
        assert_eq!(
            apply_review_search(&seeded, &request(1, "Stale plan.", None)).unwrap_err(),
            "search review cannot use an older OPPLAN"
        );
    }

    #[test]
    fn review_accepts_live_opplan_rows_and_keeps_original_rationale() {
        let seeded = state(
            1,
            json!([{
                "id": "OBJ-01",
                "phase": "recon",
                "title": "Continue recon",
                "description": "Collect the next discriminating evidence",
                "acceptance_criteria": ["evidence recorded"],
                "priority": 1,
                "status": "pending",
                "required_fact_ids": ["fact-1"]
            }]),
            json!([{
                "id": "fact-1",
                "producer_id": "producer",
                "summary": "Service exists",
                "verified": true,
                "evidence_refs": ["evidence/f1.txt"]
            }]),
            json!({"run-1:experiment": "OBJ-01"}),
        );
        let applied = apply_review_search(
            &seeded,
            &request(1, "  Keep surrounding spaces.  ", Some("OBJ-01")),
        )
        .unwrap();
        let reviewed: SearchSession = serde_json::from_str(&applied.search_state).unwrap();
        assert_eq!(reviewed.reviewed_plan_revision, 1);
        assert_eq!(reviewed.reviewed_task_ids, vec!["run-1:experiment"]);
        assert_eq!(applied.last_review, "  Keep surrounding spaces.  ");
        assert_eq!(
            applied.message,
            "Search reviewed at OPPLAN revision 1. Next: OBJ-01"
        );
    }
}
