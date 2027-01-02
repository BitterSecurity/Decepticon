//! Objective and fact dependency checks from the OSS OPPLAN graph contract.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{Objective, ObjectiveStatus, PlanFact};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraphIssue {
    pub code: String,
    pub objective_id: String,
    pub related_id: Option<String>,
}

impl GraphIssue {
    fn new(code: &str, objective_id: &str, related_id: Option<&str>) -> Self {
        Self {
            code: code.into(),
            objective_id: objective_id.into(),
            related_id: related_id.map(str::to_owned),
        }
    }

    pub fn describe(&self) -> String {
        match &self.related_id {
            Some(related) => format!("{}: {} → {related}", self.code, self.objective_id),
            None => format!("{}: {}", self.code, self.objective_id),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlanInspection {
    pub issues: Vec<GraphIssue>,
    pub status_ready_ids: Vec<String>,
}

pub fn unmet_prerequisites(
    objective: &Objective,
    by_id: &HashMap<&str, &Objective>,
    facts_by_id: &HashMap<&str, &PlanFact>,
) -> Vec<String> {
    let mut unmet = Vec::new();
    for predecessor in &objective.blocked_by {
        if by_id[predecessor.as_str()].status != ObjectiveStatus::Completed {
            unmet.push(predecessor.clone());
        }
    }
    for group in &objective.any_of {
        if !group
            .iter()
            .any(|id| by_id[id.as_str()].status == ObjectiveStatus::Completed)
        {
            unmet.push(format!("any_of:{}", group.join(",")));
        }
    }
    for id in &objective.required_fact_ids {
        let fact = facts_by_id[id.as_str()];
        if !(fact.verified
            && !fact.evidence_refs.is_empty()
            && by_id[fact.producer_id.as_str()].status == ObjectiveStatus::Completed)
        {
            unmet.push(format!("fact:{id}"));
        }
    }
    unmet
}

fn cycle_node(edges: &HashMap<String, Vec<String>>, order: &[String]) -> Option<String> {
    fn visit(
        id: &str,
        edges: &HashMap<String, Vec<String>>,
        marks: &mut HashMap<String, u8>,
    ) -> Option<String> {
        match marks.get(id).copied() {
            Some(1) => return Some(id.into()),
            Some(2) => return None,
            _ => {}
        }
        marks.insert(id.into(), 1);
        if let Some(predecessors) = edges.get(id) {
            for predecessor in predecessors {
                if let Some(cycle) = visit(predecessor, edges, marks) {
                    return Some(cycle);
                }
            }
        }
        marks.insert(id.into(), 2);
        None
    }
    let mut marks = HashMap::new();
    order.iter().find_map(|id| visit(id, edges, &mut marks))
}

pub fn inspect_plan(objectives: &[Objective], facts: &[PlanFact]) -> PlanInspection {
    let mut issues = Vec::new();
    let mut by_id = HashMap::new();
    for objective in objectives {
        if by_id.contains_key(objective.id.as_str()) {
            issues.push(GraphIssue::new("duplicate_id", &objective.id, None));
        } else {
            by_id.insert(objective.id.as_str(), objective);
        }
    }

    let mut facts_by_id = HashMap::new();
    for fact in facts {
        if facts_by_id.insert(fact.id.as_str(), fact).is_some() {
            issues.push(GraphIssue::new("duplicate_fact", &fact.id, None));
        }
        match by_id.get(fact.producer_id.as_str()) {
            None => issues.push(GraphIssue::new(
                "missing_fact_producer",
                &fact.id,
                Some(&fact.producer_id),
            )),
            Some(producer) if fact.verified && producer.status != ObjectiveStatus::Completed => {
                issues.push(GraphIssue::new(
                    "unverified_fact_producer",
                    &fact.id,
                    Some(&fact.producer_id),
                ));
            }
            _ => {}
        }
        if fact.verified && fact.evidence_refs.is_empty() {
            issues.push(GraphIssue::new(
                "verified_fact_missing_evidence",
                &fact.id,
                None,
            ));
        }
    }

    let mut dependencies: HashMap<String, Vec<String>> = HashMap::new();
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    for objective in objectives {
        let mut deps = Vec::new();
        let mut parent_edges = Vec::new();
        for group in &objective.any_of {
            if group.is_empty() {
                issues.push(GraphIssue::new("empty_alternative", &objective.id, None));
            }
        }
        for fact_id in &objective.required_fact_ids {
            match facts_by_id.get(fact_id.as_str()) {
                Some(fact) => deps.push(fact.producer_id.clone()),
                None => issues.push(GraphIssue::new(
                    "missing_fact",
                    &objective.id,
                    Some(fact_id),
                )),
            }
        }
        for predecessor in objective
            .blocked_by
            .iter()
            .chain(objective.any_of.iter().flatten())
        {
            if predecessor == &objective.id {
                issues.push(GraphIssue::new("self_dependency", &objective.id, None));
            } else if !by_id.contains_key(predecessor.as_str()) {
                issues.push(GraphIssue::new(
                    "missing_dependency",
                    &objective.id,
                    Some(predecessor),
                ));
            } else {
                deps.push(predecessor.clone());
            }
        }
        if let Some(parent) = &objective.parent_id {
            if parent == &objective.id {
                issues.push(GraphIssue::new("self_parent", &objective.id, None));
            } else if !by_id.contains_key(parent.as_str()) {
                issues.push(GraphIssue::new(
                    "missing_parent",
                    &objective.id,
                    Some(parent),
                ));
            } else {
                parent_edges.push(parent.clone());
            }
        }
        dependencies.insert(objective.id.clone(), deps);
        parents.insert(objective.id.clone(), parent_edges);
    }

    let mut completion = dependencies.clone();
    for objective in objectives {
        if let Some(parent) = &objective.parent_id
            && let Some(edges) = completion.get_mut(parent)
        {
            edges.push(objective.id.clone());
        }
    }
    let order: Vec<String> = objectives.iter().map(|row| row.id.clone()).collect();
    for (edges, code) in [
        (&dependencies, "dependency_cycle"),
        (&parents, "parent_cycle"),
        (&completion, "completion_cycle"),
    ] {
        if let Some(id) = cycle_node(edges, &order) {
            issues.push(GraphIssue::new(code, &id, None));
        }
    }
    if !issues.is_empty() {
        return PlanInspection {
            issues,
            status_ready_ids: Vec::new(),
        };
    }

    for objective in objectives {
        if objective.status.prerequisite_bound()
            && let Some(first) = unmet_prerequisites(objective, &by_id, &facts_by_id).first()
        {
            issues.push(GraphIssue::new(
                "active_prerequisite_unmet",
                &objective.id,
                Some(first),
            ));
        }
        if objective.status == ObjectiveStatus::Completed
            && objectives.iter().any(|child| {
                child.parent_id.as_deref() == Some(&objective.id) && !child.status.resolved()
            })
        {
            issues.push(GraphIssue::new(
                "parent_incomplete_children",
                &objective.id,
                None,
            ));
        }
    }
    if !issues.is_empty() {
        return PlanInspection {
            issues,
            status_ready_ids: Vec::new(),
        };
    }

    let non_leaves: HashSet<&str> = objectives
        .iter()
        .filter_map(|row| row.parent_id.as_deref())
        .collect();
    let mut ready: Vec<_> = objectives
        .iter()
        .filter(|row| {
            row.status == ObjectiveStatus::Pending
                && !non_leaves.contains(row.id.as_str())
                && unmet_prerequisites(row, &by_id, &facts_by_id).is_empty()
        })
        .collect();
    ready.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.id.cmp(&right.id))
    });
    PlanInspection {
        issues: Vec::new(),
        status_ready_ids: ready.iter().map(|row| row.id.clone()).collect(),
    }
}

#[cfg(test)]
mod tests;
