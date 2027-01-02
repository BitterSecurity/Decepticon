//! WORKFLOW stage contracts applied to OPPLAN dependency paths.

use std::collections::{HashMap, HashSet};

use crate::opplan::{Objective, ObjectiveStatus, PlanFact};

use super::{WorkflowSnapshot, WorkflowStage};

type Stages<'a> = HashMap<&'a str, &'a WorkflowStage>;

fn leaves(objectives: &[Objective]) -> Vec<&Objective> {
    let parents: HashSet<&str> = objectives
        .iter()
        .filter_map(|row| row.parent_id.as_deref())
        .collect();
    objectives
        .iter()
        .filter(|row| !parents.contains(row.id.as_str()))
        .collect()
}

fn bindings(stages: &Stages<'_>, objectives: &[Objective]) -> Option<String> {
    if stages.is_empty() {
        return None;
    }
    for row in objectives {
        if row
            .workflow_stage
            .as_deref()
            .is_some_and(|id| !stages.contains_key(id))
        {
            return Some(format!(
                "objective {} names an unregistered workflow_stage",
                row.id
            ));
        }
    }
    for row in leaves(objectives) {
        let Some(stage) = row.workflow_stage.as_deref().and_then(|id| stages.get(id)) else {
            return Some(format!(
                "objective {} requires a registered workflow_stage",
                row.id
            ));
        };
        if !row.owner.is_empty() && !stage.allows(&row.owner) {
            return Some(format!(
                "workflow stage {} requires specialist {}",
                stage.id, stage.specialist
            ));
        }
    }
    None
}

pub(crate) fn artifact_path(reference: &str) -> String {
    let absolute = reference.starts_with('/');
    let components: Vec<_> = reference
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect();
    let joined = components.join("/");
    if absolute {
        let root = if reference.starts_with("//") && !reference.starts_with("///") {
            "//"
        } else {
            "/"
        };
        format!("{root}{joined}")
    } else if joined.is_empty() {
        "/workspace".into()
    } else {
        format!("/workspace/{joined}")
    }
}

fn artifact_error<F>(stage: &WorkflowStage, rows: &[&Objective], check: &F) -> Option<String>
where
    F: Fn(&[String]) -> Option<String>,
{
    let required: Vec<_> = stage
        .required_artifacts
        .iter()
        .map(|reference| artifact_path(reference))
        .collect();
    let recorded: HashSet<_> = rows
        .iter()
        .flat_map(|row| row.evidence_refs.iter())
        .map(|reference| artifact_path(reference))
        .collect();
    let mut missing: Vec<_> = required
        .iter()
        .filter(|reference| !recorded.contains(*reference))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    if !missing.is_empty() {
        return Some(format!(
            "workflow stage {} lacks recorded artifacts: {}",
            stage.id,
            missing.join(", ")
        ));
    }
    if required.is_empty() {
        None
    } else {
        check(&required)
    }
}

fn walk_component<'a>(
    target: &Objective,
    objectives: &'a [Objective],
    facts: &[PlanFact],
    proof_only: bool,
) -> Vec<&'a Objective> {
    let by_id: HashMap<_, _> = objectives
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect();
    let fact_by_id: HashMap<_, _> = facts.iter().map(|fact| (fact.id.as_str(), fact)).collect();
    let mut pending = vec![target.id.as_str()];
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(row) = by_id.get(id) else { continue };
        pending.extend(row.blocked_by.iter().map(String::as_str));
        pending.extend(
            row.any_of
                .iter()
                .flatten()
                .map(String::as_str)
                .filter(|id| {
                    !proof_only
                        || by_id
                            .get(id)
                            .is_some_and(|row| row.status == ObjectiveStatus::Completed)
                }),
        );
        pending.extend(row.required_fact_ids.iter().filter_map(|id| {
            let fact = fact_by_id.get(id.as_str())?;
            (!proof_only || (fact.verified && !fact.evidence_refs.is_empty()))
                .then_some(fact.producer_id.as_str())
        }));
        if !proof_only || row.id != target.id {
            pending.extend(
                objectives
                    .iter()
                    .filter(|child| child.parent_id.as_deref() == Some(row.id.as_str()))
                    .map(|child| child.id.as_str()),
            );
        }
    }
    if proof_only {
        leaves(objectives)
            .into_iter()
            .filter(|row| row.id != target.id && visited.contains(row.id.as_str()))
            .collect()
    } else {
        objectives
            .iter()
            .filter(|row| visited.contains(row.id.as_str()))
            .collect()
    }
}

fn depends_on_closure<'a>(stages: &Stages<'a>, id: &str) -> HashSet<&'a str> {
    let mut pending: Vec<_> = stages[id].depends_on.iter().map(String::as_str).collect();
    let mut closure = HashSet::new();
    while let Some(id) = pending.pop() {
        if closure.insert(id) {
            pending.extend(stages[id].depends_on.iter().map(String::as_str));
        }
    }
    closure
}

fn declared_edges_error(
    stages: &Stages<'_>,
    objectives: &[Objective],
    facts: &[PlanFact],
) -> Option<String> {
    for row in leaves(objectives) {
        let Some(stage) = row.workflow_stage.as_deref().and_then(|id| stages.get(id)) else {
            continue;
        };
        let needed = depends_on_closure(stages, &stage.id);
        if needed.is_empty() {
            continue;
        }
        let declared: HashSet<_> = walk_component(row, objectives, facts, false)
            .into_iter()
            .map(|item| item.workflow_stage.as_deref().unwrap_or(""))
            .collect();
        let mut missing: Vec<_> = needed.difference(&declared).copied().collect();
        missing.sort_unstable();
        if !missing.is_empty() {
            return Some(format!(
                "objective {} (stage {}) declares no dependency edge into workflow stage(s) {}; declare blocked_by, any_of or required_fact_ids referencing an objective in each prerequisite stage so its proof is reachable",
                row.id,
                stage.id,
                missing.join(", ")
            ));
        }
    }
    None
}

fn transition<F>(
    stages: &Stages<'_>,
    objectives: &[Objective],
    target_id: &str,
    specialist: &str,
    completing: bool,
    check: &F,
    facts: &[PlanFact],
) -> Option<String>
where
    F: Fn(&[String]) -> Option<String>,
{
    if stages.is_empty() {
        return None;
    }
    if let Some(error) = bindings(stages, objectives) {
        return Some(error);
    }
    let Some(target) = objectives.iter().find(|row| row.id == target_id) else {
        return Some(format!("unknown objective: {target_id}"));
    };
    if !leaves(objectives).iter().any(|row| row.id == target.id) {
        return None;
    }
    let stage = stages[target.workflow_stage.as_deref()?];
    if !specialist.is_empty() && !stage.allows(specialist) {
        return Some(format!(
            "workflow stage {} requires specialist {}",
            stage.id, stage.specialist
        ));
    }
    let reachable = walk_component(target, objectives, facts, true);
    let mut pending: Vec<_> = stage.depends_on.iter().map(String::as_str).collect();
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let prerequisite = stages[id];
        let bound: Vec<_> = reachable
            .iter()
            .copied()
            .filter(|row| {
                row.workflow_stage.as_deref() == Some(id)
                    && row.status == ObjectiveStatus::Completed
            })
            .collect();
        if bound.is_empty() {
            return Some(format!(
                "workflow prerequisite stage incomplete on dependency path: {id}"
            ));
        }
        let errors: Vec<_> = bound
            .iter()
            .map(|row| artifact_error(prerequisite, &[*row], check))
            .collect();
        if errors.iter().all(Option::is_some) {
            return errors.into_iter().next().flatten();
        }
        pending.extend(prerequisite.depends_on.iter().map(String::as_str));
    }
    completing
        .then(|| artifact_error(stage, &[target], check))
        .flatten()
}

/// Validate stage bindings before a plan is committed.
pub fn validate_bindings(
    snapshot: &WorkflowSnapshot,
    objectives: &[Objective],
) -> Result<Option<String>, String> {
    let document = snapshot.validate()?;
    let stages: Stages<'_> = document
        .metadata
        .stages
        .iter()
        .map(|stage| (stage.id.as_str(), stage))
        .collect();
    Ok(bindings(&stages, objectives))
}

/// Validate dispatch or completion against prerequisite proof and artifacts.
pub fn validate_transition<F>(
    snapshot: &WorkflowSnapshot,
    objectives: &[Objective],
    target_id: &str,
    specialist: &str,
    completing: bool,
    check_artifacts: F,
    facts: &[PlanFact],
) -> Result<Option<String>, String>
where
    F: Fn(&[String]) -> Option<String>,
{
    let document = snapshot.validate()?;
    let stages: Stages<'_> = document
        .metadata
        .stages
        .iter()
        .map(|stage| (stage.id.as_str(), stage))
        .collect();
    Ok(transition(
        &stages,
        objectives,
        target_id,
        specialist,
        completing,
        &check_artifacts,
        facts,
    ))
}

/// Reject plans that omit declared edges or invalidate active proof.
pub fn validate_plan<F>(
    snapshot: &WorkflowSnapshot,
    objectives: &[Objective],
    check_artifacts: F,
    facts: &[PlanFact],
) -> Result<Option<String>, String>
where
    F: Fn(&[String]) -> Option<String>,
{
    let document = snapshot.validate()?;
    let stages: Stages<'_> = document
        .metadata
        .stages
        .iter()
        .map(|stage| (stage.id.as_str(), stage))
        .collect();
    if let Some(error) = bindings(&stages, objectives) {
        return Ok(Some(error));
    }
    if let Some(error) = declared_edges_error(&stages, objectives, facts) {
        return Ok(Some(error));
    }
    for row in objectives
        .iter()
        .filter(|row| row.status.prerequisite_bound())
    {
        if let Some(error) = transition(
            &stages,
            objectives,
            &row.id,
            &row.owner,
            row.status == ObjectiveStatus::Completed,
            &check_artifacts,
            facts,
        ) {
            return Ok(Some(error));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Case {
        name: String,
        source: String,
        objectives: Vec<Objective>,
        facts: Vec<PlanFact>,
        target: Option<String>,
        specialist: String,
        completing: bool,
        artifact_error: Option<String>,
        bindings: Option<String>,
        plan: Option<String>,
        transition: Option<String>,
    }

    #[test]
    fn python_recorded_workflow_opplan_gates_match() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/workflow_opplan_cases.json"))
                .expect("Python-recorded cases");
        assert_eq!(cases.len(), 22);
        for case in cases {
            let snapshot = WorkflowSnapshot::from_source(case.source).expect(&case.name);
            let check = |_: &[String]| case.artifact_error.clone();
            assert_eq!(
                validate_bindings(&snapshot, &case.objectives).unwrap(),
                case.bindings,
                "{} bindings",
                case.name
            );
            assert_eq!(
                validate_plan(&snapshot, &case.objectives, check, &case.facts).unwrap(),
                case.plan,
                "{} plan",
                case.name
            );
            if let Some(id) = &case.target {
                let target = case
                    .objectives
                    .iter()
                    .find(|row| &row.id == id)
                    .expect("target objective");
                assert_eq!(
                    validate_transition(
                        &snapshot,
                        &case.objectives,
                        &target.id,
                        &case.specialist,
                        case.completing,
                        check,
                        &case.facts,
                    )
                    .unwrap(),
                    case.transition,
                    "{} transition",
                    case.name
                );
            }
        }
    }

    #[test]
    fn transition_uses_only_objectives_in_the_plan() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../fixtures/workflow_opplan_cases.json"))
                .expect("Python-recorded cases");
        let case = &cases[2];
        let snapshot = WorkflowSnapshot::from_source(case.source.clone()).unwrap();
        assert_eq!(
            validate_transition(
                &snapshot,
                &case.objectives,
                "forged-target",
                "finding_verifier",
                false,
                |_| None,
                &case.facts,
            )
            .unwrap(),
            Some("unknown objective: forged-target".into())
        );
    }
}
