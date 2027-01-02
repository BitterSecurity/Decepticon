//! Checkpoint records and pure transitions for the coordinator's search contract.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU64;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::opplan::ObjectiveStatus;

mod coverage;
pub(crate) mod evidence;
pub mod runtime;
pub mod specialist_return;

/// Python `TERMINAL_CANDIDATE_STATUSES` for `search_exhausted`.
pub const TERMINAL_CANDIDATE_STATUSES: [&str; 3] = ["refuted", "blocked", "independently_verified"];

/// Python `TERMINAL_CANDIDATE_STATUS_TEXT`.
pub const TERMINAL_CANDIDATE_STATUS_TEXT: &str = "refuted, blocked, or independently_verified";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Version2;

impl Serialize for Version2 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(2)
    }
}

impl<'de> Deserialize<'de> for Version2 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match u8::deserialize(deserializer)? {
            2 => Ok(Self),
            _ => Err(D::Error::custom("unsupported search schema_version")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchStatus {
    #[default]
    Searching,
    Terminal,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    GoalMet,
    BudgetExhausted,
    SearchExhausted,
    Blocked,
    OperatorStopped,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSession {
    #[serde(default)]
    pub schema_version: Version2,
    pub thread_id: String,
    pub run_id: String,
    pub started_at: String,
    #[serde(default)]
    pub status: SearchStatus,
    #[serde(default)]
    pub plan_revision: i64,
    #[serde(default)]
    pub max_dispatches: Option<NonZeroU64>,
    #[serde(default)]
    pub reviewed_task_ids: Vec<String>,
    #[serde(default)]
    pub reviewed_plan_revision: i64,
    #[serde(default)]
    pub disposition: Option<Disposition>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub final_attempts: i64,
}

impl SearchSession {
    pub fn new(thread_id: String, run_id: String, started_at: String) -> Self {
        Self {
            schema_version: Version2,
            thread_id,
            run_id,
            started_at,
            status: SearchStatus::Searching,
            plan_revision: 0,
            max_dispatches: None,
            reviewed_task_ids: Vec::new(),
            reviewed_plan_revision: 0,
            disposition: None,
            reason: String::new(),
            final_attempts: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SearchReceipt {
    #[serde(default)]
    pub schema_version: Version2,
    pub thread_id: String,
    pub run_id: String,
    pub plan_revision: i64,
    pub disposition: Disposition,
    pub reason: String,
    pub goal_finding_uuids: Vec<String>,
    pub report_document_uuid: String,
    pub report_revision: i64,
    pub report_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct SearchObjective {
    pub id: String,
    pub status: ObjectiveStatus,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub any_of: Vec<Vec<String>>,
    #[serde(default)]
    pub required_fact_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct SearchFact {
    pub id: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

pub type SearchEvents = IndexMap<String, String>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchContractError(pub &'static str);

impl fmt::Display for SearchContractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for SearchContractError {}

pub fn merge_search_events(
    left: Option<&SearchEvents>,
    right: Option<&SearchEvents>,
) -> Result<SearchEvents, SearchContractError> {
    let mut merged = left.cloned().unwrap_or_default();
    for (key, value) in right.into_iter().flatten() {
        if merged.get(key).is_some_and(|prior| prior != value) {
            return Err(SearchContractError(
                "task event identity cannot be reassigned",
            ));
        }
        merged.insert(key.clone(), value.clone());
    }
    Ok(merged)
}

pub fn current_events(session: &SearchSession, events: &SearchEvents) -> SearchEvents {
    let prefix = format!("{}:", session.run_id);
    events
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

pub fn review_plan(
    session: &SearchSession,
    events: &SearchEvents,
    plan_revision: i64,
) -> Result<SearchSession, SearchContractError> {
    if plan_revision < session.reviewed_plan_revision {
        return Err(SearchContractError(
            "search review cannot use an older OPPLAN",
        ));
    }
    let mut reviewed = session.clone();
    reviewed.reviewed_task_ids = current_events(session, events).into_keys().collect();
    reviewed.reviewed_plan_revision = plan_revision;
    reviewed.plan_revision = plan_revision;
    reviewed.final_attempts = 0;
    Ok(reviewed)
}

pub fn ready_objectives(objectives: &[SearchObjective], facts: &[SearchFact]) -> Vec<String> {
    let by_id: HashMap<&str, &SearchObjective> = objectives
        .iter()
        .map(|objective| (objective.id.as_str(), objective))
        .collect();
    let parents: HashSet<&str> = objectives
        .iter()
        .filter_map(|objective| objective.parent_id.as_deref())
        .collect();
    let verified: HashSet<&str> = facts
        .iter()
        .filter(|fact| fact.verified && !fact.evidence_refs.is_empty())
        .map(|fact| fact.id.as_str())
        .collect();
    objectives
        .iter()
        .filter(|objective| {
            !parents.contains(objective.id.as_str())
                && objective.status.actionable()
                && objective.blocked_by.iter().all(|id| {
                    by_id
                        .get(id.as_str())
                        .is_some_and(|row| row.status == ObjectiveStatus::Completed)
                })
                && objective.any_of.iter().all(|group| {
                    group.iter().any(|id| {
                        by_id
                            .get(id.as_str())
                            .is_some_and(|row| row.status == ObjectiveStatus::Completed)
                    })
                })
                && objective
                    .required_fact_ids
                    .iter()
                    .all(|id| verified.contains(id.as_str()))
        })
        .map(|objective| objective.id.clone())
        .collect()
}

pub fn independently_verified_requires_attestation(
    document_uuid: impl std::fmt::Display,
) -> String {
    format!(
        "{document_uuid}: independently_verified requires a current verifier attestation of this candidate and live evidence"
    )
}

#[cfg(test)]
mod tests;
