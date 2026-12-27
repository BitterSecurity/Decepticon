//! Splits objectives into waves that can run at the same time.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::Path;

use indexmap::{IndexMap, IndexSet};
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use crate::python_tool::{
    error_json, list, object, pretty, python_error, python_tool, text_arg, truthy, type_name,
};

type Dependencies = IndexMap<Value, IndexSet<Value>>;

fn hashable(value: &Value) -> Result<Value, Fail> {
    if matches!(value, Value::Array(_) | Value::Object(_)) {
        return Err(python_error(
            "TypeError",
            format!("unhashable type: '{}'", type_name(value)),
        ));
    }
    Ok(value.clone())
}

fn dependency_graph(objectives: &[Value]) -> Result<Dependencies, Fail> {
    let mut graph = Dependencies::new();
    for objective in objectives {
        let objective = object(objective)?;
        let id = hashable(objective.get("id").unwrap_or(&json!("")))?;
        let depends_on = match objective.get("depends_on") {
            Some(value) if truthy(value) => match value {
                // Python builds a set from any iterable: text gives its characters.
                Value::String(text) => text.chars().map(|ch| json!(ch.to_string())).collect(),
                value => list(Some(value))?
                    .iter()
                    .map(hashable)
                    .collect::<Result<_, _>>()?,
            },
            _ => IndexSet::new(),
        };
        graph.insert(id, depends_on);
    }
    Ok(graph)
}

fn sort_ids(ids: &mut [Value]) -> Result<(), Fail> {
    if ids.len() < 2 {
        return Ok(());
    }
    if ids.iter().all(Value::is_string) {
        ids.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    } else if ids.iter().all(Value::is_number) {
        ids.sort_by(|left, right| {
            let number = |id: &Value| id.as_f64().unwrap_or(f64::INFINITY);
            number(left).total_cmp(&number(right))
        });
    } else {
        return Err(python_error(
            "TypeError",
            "objective ids of different types cannot be ordered",
        ));
    }
    Ok(())
}

/// Groups ids into waves. A cycle is broken by releasing the first waiting id.
fn waves(graph: &Dependencies) -> Result<Vec<Vec<Value>>, Fail> {
    let mut waiting: Vec<_> = graph.iter().collect();
    let mut completed: HashSet<&Value> = HashSet::new();
    let mut groups = Vec::new();
    while !waiting.is_empty() {
        let (mut ready, mut blocked): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .partition(|(_, needs)| needs.iter().all(|need| completed.contains(need)));
        if ready.is_empty() {
            ready.push(blocked.remove(0));
        }
        completed.extend(ready.iter().map(|(id, _)| *id));
        let mut group: Vec<Value> = ready.iter().map(|(id, _)| (*id).clone()).collect();
        sort_ids(&mut group)?;
        groups.push(group);
        waiting = blocked;
    }
    Ok(groups)
}

/// Marks which objectives of a state's OPPLAN can run at the same time. As in
/// Python, no agent installs this.
#[derive(Clone, Copy, Debug)]
pub struct ParallelDispatch {
    pub max_parallel: NonZeroUsize,
}

impl Default for ParallelDispatch {
    fn default() -> Self {
        Self {
            max_parallel: const { NonZeroUsize::new(4).unwrap() },
        }
    }
}

impl ParallelDispatch {
    /// Adds `parallel_groups`, waves of at most `max_parallel` ids, to `state`.
    pub fn annotate(&self, state: &mut Map<String, Value>) -> Result<(), Fail> {
        let objectives = match state.get("opplan").filter(|opplan| truthy(opplan)) {
            Some(opplan) => object(opplan)?
                .get("objectives")
                .filter(|list| truthy(list)),
            None => None,
        };
        let Some(objectives) = objectives else {
            return Ok(());
        };
        let groups = waves(&dependency_graph(list(Some(objectives))?)?)?;
        let capped = groups
            .iter()
            .flat_map(|group| group.chunks(self.max_parallel.get()));
        let capped: Vec<_> = capped.collect();
        let groups = json!(capped);
        state.insert("parallel_groups".into(), groups);
        state.insert("parallel_dispatch_enabled".into(), json!(true));
        Ok(())
    }
}

fn describe(id: &Value, objectives: &[Value], graph: &Dependencies) -> Value {
    let name = objectives
        .iter()
        .find(|objective| objective.get("id") == Some(id))
        .and_then(|objective| objective.get("name"))
        .unwrap_or(id);
    json!({"id": id, "name": name, "depends_on": graph[id]})
}

fn analyze(opplan: &Value) -> Result<String, Fail> {
    let objectives = match object(opplan)?.get("objectives") {
        Some(objectives) if truthy(objectives) => objectives,
        _ => {
            return Ok(pretty(
                &json!({"error": "no objectives found", "waves": []}),
            ));
        }
    };
    let objectives = list(Some(objectives))?;
    let graph = dependency_graph(objectives)?;
    let groups = waves(&graph)?;
    let speedup = objectives.len() as f64 / groups.len().max(1) as f64;
    let speedup = format!("{speedup:.2}")
        .parse::<f64>()
        .map_err(|error| python_error("ValueError", error.to_string()))?;
    let described: Vec<Value> = groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            let members: Vec<Value> = group
                .iter()
                .map(|id| describe(id, objectives, &graph))
                .collect();
            json!({"wave": index + 1, "objectives": members})
        })
        .collect();
    Ok(pretty(&json!({
        "total_objectives": objectives.len(),
        "total_waves": groups.len(),
        "theoretical_speedup": format!("{speedup:?}x"),
        "waves": described,
    })))
}

fn track(wave: &Value) -> Result<String, Fail> {
    let objectives = list(object(wave)?.get("objectives"))?;
    let (mut completed, mut running, mut pending) = (0, 0, 0);
    let mut failed = Vec::new();
    for objective in objectives {
        let objective = object(objective)?;
        match objective.get("status") {
            None | Some(Value::Null) => pending += 1,
            Some(Value::String(status)) => match status.as_str() {
                "completed" => completed += 1,
                "failed" => failed.push(objective.get("id").cloned().unwrap_or(Value::Null)),
                "running" => running += 1,
                "pending" => pending += 1,
                _ => {}
            },
            Some(_) => {}
        }
    }
    let all_done = completed + failed.len() == objectives.len();
    Ok(pretty(&json!({
        "wave_complete": all_done,
        "total": objectives.len(),
        "completed": completed,
        "failed": failed.len(),
        "running": running,
        "pending": pending,
        "can_proceed_to_next_wave": all_done,
        "failed_objectives": failed,
    })))
}

fn call(name: &str, _workspace: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let parsed = |argument| serde_json::from_str::<Value>(text_arg(args, argument, ""));
    let reply = match name {
        "analyze_objective_parallelism" => parsed("opplan_json").map(|opplan| analyze(&opplan)),
        "track_parallel_execution" => parsed("wave_json").map(|wave| track(&wave)),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    reply.unwrap_or_else(|_| Ok(error_json("invalid JSON")))
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "analyze_objective_parallelism",
            "Analyze an OPPLAN's objectives for parallel execution opportunities.\n\nWHEN TO USE: Before dispatching objectives to sub-agents. Identifies\nwhich objectives can run concurrently based on their dependency graph.\n\nArgs:\n    opplan_json: JSON string of the OPPLAN containing objectives with\n                 'id' and 'depends_on' fields.\n\nReturns:\n    JSON with parallel execution waves, estimated speedup, and\n    the dependency graph visualization.",
            &[("opplan_json", None)],
            call,
        ),
        python_tool(
            "track_parallel_execution",
            "Track the status of a parallel execution wave.\n\nWHEN TO USE: During parallel objective execution to monitor which\nobjectives in the current wave have completed.\n\nArgs:\n    wave_json: JSON with objective IDs and their statuses.",
            &[("wave_json", None)],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    #[test]
    fn parallel_tools_match_recorded_python_calls() {
        parity::assert_matches(
            include_str!("../../fixtures/parity/orchestration.json"),
            &tools(),
            call,
        );
    }

    #[test]
    fn state_annotations_match_recorded_python_calls() {
        let units = include_str!("../../fixtures/parity-units/internals_middleware.json");
        crate::research::recon_replay::each_unit(units, "parallel_dispatch", |args, expected| {
            let mut state = args[0].as_object().unwrap().clone();
            let max_parallel = args[1].as_u64().unwrap() as usize;
            let max_parallel = NonZeroUsize::new(max_parallel).unwrap();
            let actual = match (ParallelDispatch { max_parallel }).annotate(&mut state) {
                Ok(()) => Value::Object(state),
                Err(error) => json!({"raises": error.kind()}),
            };
            assert_eq!(actual, *expected, "{}", args[0]);
        });
    }
}
