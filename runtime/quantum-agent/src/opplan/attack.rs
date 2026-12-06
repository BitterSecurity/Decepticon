//! Canonical Enterprise ATT&CK v19.2 mappings from the OSS pinned catalog.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::Value;

use super::{AttackAnnotation, AttackTechnique, Objective};

const SOURCE: &str = include_str!("../../assets/attack_catalog_19_2.json");
static CATALOG: OnceLock<Value> = OnceLock::new();

fn catalog() -> &'static Value {
    CATALOG.get_or_init(|| serde_json::from_str(SOURCE).expect("bundled ATT&CK catalog"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn canonical_annotation(
    tactic_id: &str,
    technique_ids: &[String],
) -> Result<AttackAnnotation, String> {
    let catalog = catalog();
    let version = text(catalog, "version");
    let tactic = catalog["tactics"]
        .get(tactic_id)
        .ok_or_else(|| format!("Unknown or revoked ATT&CK tactic '{tactic_id}' in v{version}"))?;
    let mut seen = HashSet::new();
    let mut techniques = Vec::new();
    for id in technique_ids {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let entry = catalog["techniques"].get(id).ok_or_else(|| {
            let replacement = catalog["replaced_by"]
                .get(id)
                .and_then(Value::as_str)
                .map(|value| format!("; official replacement: {value}"))
                .unwrap_or_default();
            format!("Unknown or revoked ATT&CK technique '{id}' in v{version}{replacement}")
        })?;
        let tactics = entry["tactics"]
            .as_array()
            .ok_or_else(|| "invalid bundled ATT&CK catalog".to_owned())?;
        if !tactics
            .iter()
            .any(|value| value.as_str() == Some(tactic_id))
        {
            let allowed = tactics
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "ATT&CK technique {id} does not belong to {tactic_id} in v{version}; catalog tactics: {allowed}"
            ));
        }
        techniques.push(AttackTechnique {
            id: id.clone(),
            name: text(entry, "name").into(),
            description: text(entry, "description").into(),
        });
    }
    Ok(AttackAnnotation {
        catalog: text(catalog, "catalog").into(),
        version: version.into(),
        tactic_id: tactic_id.into(),
        tactic_name: text(tactic, "name").into(),
        tactic_description: text(tactic, "description").into(),
        techniques,
    })
}

pub fn canonicalize_rows(
    rows: Vec<Value>,
    existing: &HashMap<String, Objective>,
) -> Result<Vec<Value>, String> {
    rows.into_iter()
        .map(|mut row| {
            let id = row.get("id").and_then(Value::as_str).ok_or("objective id is missing")?.to_owned();
            let previous = existing.get(&id);
            if previous.is_some_and(|old| serde_json::from_value::<Objective>(row.clone()).is_ok_and(|candidate| &candidate == old)) {
                return Ok(row);
            }
            let technique_ids = row.get("mitre").and_then(Value::as_array).map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
            let tactic_id = row.get("attack_tactic_id").and_then(Value::as_str)
                .or_else(|| row.get("attack").and_then(|attack| attack.get("tactic_id")).and_then(Value::as_str));
            let Some(tactic_id) = tactic_id.map(str::to_owned) else {
                if !technique_ids.is_empty() {
                    if previous.is_some_and(|old| old.attack.is_none() && old.mitre == technique_ids) {
                        row.as_object_mut().unwrap().remove("attack_tactic_id");
                        return Ok(row);
                    }
                    return Err(format!("Objective {id} has ATT&CK techniques but no tactic_id; select a tactic from the v19.2 catalog"));
                }
                row.as_object_mut().unwrap().remove("attack_tactic_id");
                return Ok(row);
            };
            let annotation = canonical_annotation(&tactic_id, &technique_ids)?;
            let object = row.as_object_mut().ok_or("objective must be an object")?;
            object.remove("attack_tactic_id");
            object.insert("attack".into(), serde_json::to_value(annotation).map_err(|error| error.to_string())?);
            Ok(row)
        })
        .collect()
}

#[cfg(test)]
mod tests;
