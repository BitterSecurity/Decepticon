//! `Tactic` and `Technique` nodes from a local MITRE ATT&CK Enterprise bundle.
//!
//! This module never uses the network; `stix_bootstrap` fetches the bundle.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::model::{End, Graph, Node};
use super::seeds::text;
use super::stix_bootstrap::ATTACK_VERSION;
use crate::python_tool::{list, object, python_error, truthy};

type Object = Map<String, Value>;

#[derive(Default)]
struct Bundle {
    /// STIX id to ATT&CK id.
    ids: HashMap<String, String>,
    techniques: BTreeMap<String, Object>,
    /// Short name to ATT&CK id and object.
    tactics: BTreeMap<String, (String, Object)>,
    subtechniques: Vec<Object>,
}

fn flag(object: &Object, key: &str) -> bool {
    object.get(key).is_some_and(truthy)
}

fn string(object: &Object, key: &str) -> String {
    match object.get(key) {
        Some(value) if truthy(value) => text(value),
        _ => String::new(),
    }
}

/// Python `object.get(key) or []`.
fn items<'a>(object: &'a Object, key: &str) -> Result<&'a [Value], Fail> {
    list(object.get(key).filter(|value| truthy(value)))
}

fn attack_id(object_: &Object) -> Result<Option<String>, Fail> {
    for reference in items(object_, "external_references")? {
        let reference = object(reference)?;
        if reference.get("source_name").and_then(Value::as_str) == Some("mitre-attack") {
            let id = reference.get("external_id").and_then(Value::as_str);
            if let Some(id) = id.filter(|id| !id.is_empty()) {
                return Ok(Some(id.into()));
            }
        }
    }
    Ok(None)
}

impl Bundle {
    fn read(path: &Path) -> Result<Self, Fail> {
        let shown = path.display();
        let raw = std::fs::read_to_string(path)
            .map_err(|error| python_error("OSError", format!("{shown}: {error}")))?;
        let payload: Value = serde_json::from_str(&raw)
            .map_err(|error| python_error("JSONDecodeError", format!("{shown}: {error}")))?;
        let Some(Value::Array(objects)) = object(&payload)?.get("objects") else {
            let message = format!("{shown}: 'objects' must be a list");
            return Err(python_error("ValueError", message));
        };
        let mut bundle = Self::default();
        for object in objects.iter().filter_map(Value::as_object) {
            bundle.add(object)?;
        }
        Ok(bundle)
    }

    fn add(&mut self, object: &Object) -> Result<(), Fail> {
        let kind = object.get("type").and_then(Value::as_str);
        if kind == Some("relationship") {
            let relation = object.get("relationship_type").and_then(Value::as_str);
            if relation == Some("subtechnique-of") {
                self.subtechniques.push(object.clone());
            }
            return Ok(());
        }
        if !matches!(kind, Some("x-mitre-tactic" | "attack-pattern")) {
            return Ok(());
        }
        let Some(id) = attack_id(object)? else {
            return Ok(());
        };
        if flag(object, "revoked") || flag(object, "x_mitre_deprecated") {
            return Ok(());
        }
        let stix_id = object.get("id").and_then(Value::as_str).unwrap_or("");
        if kind == Some("attack-pattern") {
            self.techniques.insert(id.clone(), object.clone());
        } else {
            let short_name = string(object, "x_mitre_shortname");
            if short_name.is_empty() {
                return Ok(());
            }
            let tactic = (id.clone(), object.clone());
            self.tactics.insert(short_name, tactic);
        }
        self.ids.insert(stix_id.into(), id);
        Ok(())
    }

    fn technique(&self, graph: &mut Graph, id: &str, technique: &Object) -> Result<(), Fail> {
        let is_sub = flag(technique, "x_mitre_is_subtechnique");
        let parent = match id.split_once('.') {
            Some((parent, _)) if is_sub => parent,
            _ => "",
        };
        let mut platforms: Vec<_> = items(technique, "x_mitre_platforms")?
            .iter()
            .map(text)
            .collect();
        platforms.sort();
        let mut properties = common(id, technique);
        properties["is_subtechnique"] = json!(is_sub);
        properties["parent_id"] = json!(parent);
        properties["platforms"] = json!(platforms);
        graph.nodes.push(Node::new("Technique", "id", properties));
        for phase in items(technique, "kill_chain_phases")? {
            let phase = object(phase)?;
            if phase.get("kill_chain_name").and_then(Value::as_str) != Some("mitre-attack") {
                continue;
            }
            let name = phase.get("phase_name").and_then(Value::as_str);
            if let Some((tactic, _)) = name.and_then(|name| self.tactics.get(name)) {
                let tactic = End::new("Tactic", "id", tactic);
                graph.connect(tactic, "HAS_TECHNIQUE", End::new("Technique", "id", id));
            }
        }
        Ok(())
    }
}

/// Properties of tactics and techniques. Revoked and deprecated objects are
/// filtered out before, so those two are always false.
fn common(id: &str, object: &Object) -> Value {
    json!({
        "id": id,
        "name": string(object, "name"),
        "description": string(object, "description"),
        "matrix": "enterprise",
        "framework": "attack",
        "attck_version": ATTACK_VERSION,
        "deprecated": false,
        "revoked": false,
    })
}

pub(super) fn emit(graph: &mut Graph, path: &Path) -> Result<(), Fail> {
    let bundle = Bundle::read(path)?;
    for (short_name, (id, tactic)) in &bundle.tactics {
        let mut properties = common(id, tactic);
        properties["shortname"] = json!(short_name);
        graph.nodes.push(Node::new("Tactic", "id", properties));
    }
    for (id, technique) in &bundle.techniques {
        bundle.technique(graph, id, technique)?;
    }
    for relation in &bundle.subtechniques {
        let id = |key: &str| bundle.ids.get(relation.get(key)?.as_str()?);
        if let (Some(sub), Some(parent)) = (id("source_ref"), id("target_ref")) {
            graph.connect(
                End::new("Technique", "id", parent),
                "HAS_SUBTECHNIQUE",
                End::new("Technique", "id", sub),
            );
        }
    }
    let version = json!({
        "matrix": "enterprise", "version": ATTACK_VERSION, "framework": "attack",
    });
    graph
        .nodes
        .push(Node::new("MatrixVersion", "matrix", version));
    Ok(())
}
