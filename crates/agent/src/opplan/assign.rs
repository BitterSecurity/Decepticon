//! Server-owned objective IDs and positional DAG references.

use std::collections::HashSet;

use quantum_agent_harness::quantum_agent::pycompat::py_repr;
use serde_json::{Value, json};

pub struct Assigned {
    pub objectives: Vec<Value>,
    pub facts: Vec<Value>,
    pub issued: Vec<(usize, String)>,
}

fn resolve(
    reference: &Value,
    ids: &[String],
    existing_ids: &HashSet<String>,
) -> Result<String, String> {
    if let Some(id) = reference.as_str() {
        if existing_ids.contains(id) {
            return Ok(id.into());
        }
        if id == "0"
            || (!id.starts_with('0') && !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit()))
        {
            let position = id.parse::<usize>().ok();
            if let Some(position) = position.filter(|position| *position < ids.len()) {
                return Ok(ids[position].clone());
            }
            return Err(format!(
                "Objective position {id} is outside this DAG submission"
            ));
        }
        let candidate = id.trim().trim_start_matches(['+', '-']);
        if !candidate.is_empty() && candidate.bytes().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "Invalid objective position {}; use a zero-based decimal without signs, whitespace, or leading zeros",
                py_repr(reference)
            ));
        }
        return Ok(id.into());
    }
    if reference.is_number()
        && let Some(position) = reference.as_i64()
    {
        if position < 0 || position as usize >= ids.len() {
            return Err(format!(
                "Objective position {position} is outside this DAG submission"
            ));
        }
        return Ok(ids[position as usize].clone());
    }
    Err(format!(
        "Invalid objective reference {}; use an ID or array position",
        py_repr(reference)
    ))
}

pub fn assign_ids(
    objectives: Vec<Value>,
    facts: Vec<Value>,
    existing_ids: &HashSet<String>,
    mut new_id: impl FnMut() -> String,
) -> Result<Assigned, String> {
    let mut ids = Vec::with_capacity(objectives.len());
    let mut issued = Vec::new();
    for (index, row) in objectives.iter().enumerate() {
        let object = row
            .as_object()
            .ok_or_else(|| format!("Objective at position {index} must be an object"))?;
        let id = match object.get("id") {
            None | Some(Value::Null) => {
                let id = new_id();
                issued.push((index, id.clone()));
                id
            }
            Some(Value::String(id)) if existing_ids.contains(id) => id.clone(),
            _ => {
                return Err(format!(
                    "Objective at position {index} supplies an unknown ID; omit id for a new node so the server can issue it"
                ));
            }
        };
        ids.push(id);
    }
    let mut resolved = Vec::with_capacity(objectives.len());
    for (index, mut row) in objectives.into_iter().enumerate() {
        let original = row.as_object().expect("checked above").clone();
        let blocked_by = original
            .get("blocked_by")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let any_of = original
            .get("any_of")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let blocked_by = blocked_by
            .iter()
            .map(|reference| resolve(reference, &ids, existing_ids))
            .collect::<Result<Vec<_>, _>>()?;
        let any_of = any_of
            .iter()
            .map(|group| {
                group
                    .as_array()
                    .ok_or_else(|| "any_of group must be an array".to_owned())?
                    .iter()
                    .map(|reference| resolve(reference, &ids, existing_ids))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let object = row.as_object_mut().expect("checked above");
        object.insert("id".into(), json!(ids[index]));
        object.insert("blocked_by".into(), json!(blocked_by));
        object.insert("any_of".into(), json!(any_of));
        if let Some(parent) = original.get("parent_id").filter(|value| !value.is_null()) {
            object.insert(
                "parent_id".into(),
                json!(resolve(parent, &ids, existing_ids)?),
            );
        }
        resolved.push(row);
    }
    let mut resolved_facts = Vec::with_capacity(facts.len());
    for mut fact in facts {
        if let Some(reference) = fact.get("producer_id").cloned() {
            let id = resolve(&reference, &ids, existing_ids)?;
            fact.as_object_mut()
                .ok_or("fact must be an object")?
                .insert("producer_id".into(), json!(id));
        }
        resolved_facts.push(fact);
    }
    Ok(Assigned {
        objectives: resolved,
        facts: resolved_facts,
        issued,
    })
}

#[cfg(test)]
mod tests;
