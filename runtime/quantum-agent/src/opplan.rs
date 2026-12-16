//! Versioned OPPLAN domain records, shared by the planner and task dispatcher.

pub mod assign;
pub mod attack;
pub mod commit;
pub mod dispatch;
pub mod evidence;
pub mod fact;
pub mod graph;
pub mod guard;
pub mod load;
pub mod persist;
pub mod read;
pub mod runtime;
pub mod status;
pub mod update;

use serde::{Deserialize, Deserializer, Serialize, de::Error};

fn nonempty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.is_empty() {
        return Err(D::Error::custom("String should have at least 1 character"));
    }
    Ok(value)
}

fn workflow_stage<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    if let Some(stage) = &value
        && (stage.is_empty()
            || !stage.as_bytes()[0].is_ascii_lowercase()
            || !stage.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
            }))
    {
        return Err(D::Error::custom("invalid workflow_stage"));
    }
    Ok(value)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttackTechnique {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttackAnnotation {
    pub catalog: String,
    pub version: String,
    pub tactic_id: String,
    pub tactic_name: String,
    pub tactic_description: String,
    #[serde(default)]
    pub techniques: Vec<AttackTechnique>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectivePhase {
    Recon,
    InitialAccess,
    PostExploit,
    C2,
    Exfiltration,
    Reporting,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectiveStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Blocked,
    Cancelled,
}

impl ObjectiveStatus {
    pub fn resolved(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    pub fn prerequisite_bound(self) -> bool {
        matches!(self, Self::InProgress | Self::Completed)
    }

    pub fn actionable(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::InProgress | Self::Cancelled)
                | (
                    Self::InProgress,
                    Self::Completed | Self::Blocked | Self::Cancelled
                )
                | (
                    Self::Blocked,
                    Self::InProgress | Self::Completed | Self::Cancelled
                )
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OpsecLevel {
    Loud,
    #[default]
    Standard,
    Careful,
    Quiet,
    Silent,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum C2Tier {
    #[default]
    Interactive,
    ShortHaul,
    LongHaul,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectiveOutcome {
    Finding,
    NoFinding,
    ObjectiveMet,
    Inconclusive,
    InfrastructureError,
    ScopeRefused,
    Invalidated,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Objective {
    pub id: String,
    pub phase: ObjectivePhase,
    #[serde(default, deserialize_with = "workflow_stage")]
    pub workflow_stage: Option<String>,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    #[serde(default)]
    pub status: ObjectiveStatus,
    #[serde(default)]
    pub mitre: Vec<String>,
    #[serde(default)]
    pub attack: Option<AttackAnnotation>,
    #[serde(default)]
    pub opsec: OpsecLevel,
    #[serde(default)]
    pub opsec_notes: String,
    #[serde(default)]
    pub c2_tier: C2Tier,
    #[serde(default)]
    pub concessions: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub any_of: Vec<Vec<String>>,
    #[serde(default)]
    pub required_fact_ids: Vec<String>,
    #[serde(default)]
    pub outcome: Option<ObjectiveOutcome>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub assigned_document_uuids: Vec<uuid::Uuid>,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PlanFact {
    #[serde(deserialize_with = "nonempty")]
    pub id: String,
    #[serde(deserialize_with = "nonempty")]
    pub producer_id: String,
    #[serde(deserialize_with = "nonempty")]
    pub summary: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Opplan {
    pub engagement_name: String,
    pub threat_profile: String,
    #[serde(default)]
    pub objectives: Vec<Objective>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub facts: Vec<PlanFact>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::Value;

    #[derive(Deserialize)]
    struct Case<T> {
        input: Value,
        expected: T,
    }

    #[derive(Deserialize)]
    struct Cases {
        objectives: Vec<Case<Value>>,
        facts: Vec<Case<Value>>,
    }

    #[test]
    fn python_model_defaults_and_serialization_match() {
        let cases: Cases =
            serde_json::from_str(include_str!("../fixtures/opplan_model_cases.json"))
                .expect("Python model cases");
        for case in cases.objectives {
            let objective: Objective = serde_json::from_value(case.input).expect("objective");
            assert_eq!(serde_json::to_value(objective).unwrap(), case.expected);
        }
        for case in cases.facts {
            let fact: PlanFact = serde_json::from_value(case.input).expect("fact");
            assert_eq!(serde_json::to_value(fact).unwrap(), case.expected);
        }
    }

    #[test]
    fn status_transition_contract() {
        assert!(ObjectiveStatus::Pending.can_transition_to(ObjectiveStatus::InProgress));
        assert!(ObjectiveStatus::Blocked.can_transition_to(ObjectiveStatus::Completed));
        assert!(!ObjectiveStatus::Completed.can_transition_to(ObjectiveStatus::InProgress));
        assert!(!ObjectiveStatus::Pending.can_transition_to(ObjectiveStatus::Completed));
    }

    #[test]
    fn objective_and_fact_constraints_match_python() {
        let objective = serde_json::json!({
            "id":"OBJ", "phase":"recon", "title":"Inspect", "description":"Inspect",
            "acceptance_criteria":["Evidence"], "priority":1,
            "workflow_stage":"Bad Stage"
        });
        assert!(serde_json::from_value::<Objective>(objective).is_err());
        let fact = serde_json::json!({"id":"", "producer_id":"OBJ", "summary":"Observed"});
        assert!(serde_json::from_value::<PlanFact>(fact).is_err());
    }
}
