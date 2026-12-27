//! Phase, asset type and Map-of-Concepts seeds.
//!
//! The YAML files are copies of the Python package's; a test compares them.
//! Validation is strict because seed drift would corrupt the graph silently.

use std::collections::{BTreeSet, HashMap};

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::model::{End, Graph, Node};
use crate::python_tool::{python_error, truthy};
use crate::python_value::{python_repr, python_repr_str};

pub(super) const PHASES: (&str, &str) = ("phases.yaml", include_str!("seeds/phases.yaml"));
pub(super) const ASSET_TYPES: (&str, &str) =
    ("asset_types.yaml", include_str!("seeds/asset_types.yaml"));
pub(super) const MOCS: (&str, &str) = ("moc.yaml", include_str!("seeds/moc.yaml"));

/// A seed file: its name for error messages, and its text.
type Source<'a> = (&'a str, &'a str);

pub(super) struct Phase {
    name: String,
    order: i64,
    kind: String,
}

pub(super) struct AssetType {
    name: String,
    category: String,
    phases: Vec<String>,
}

pub(super) struct Moc {
    pub name: String,
    pub parent_phase: String,
    description: String,
}

fn invalid(message: String) -> Fail {
    python_error("ValueError", message)
}

/// Python `str(value)`.
pub(super) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => python_repr(other),
    }
}

/// The mappings listed under `key`, with unique names and the required fields.
fn entries(source: Source, key: &str, what: &str, fields: &[&str]) -> Result<Vec<Value>, Fail> {
    let (file, yaml) = source;
    let raw: Value = serde_yaml::from_str(yaml)
        .map_err(|error| python_error("YAMLError", format!("{file}: {error}")))?;
    let raw = raw
        .as_object()
        .ok_or_else(|| invalid(format!("{file}: expected YAML mapping at top level")))?;
    let Some(Value::Array(entries)) = raw.get(key) else {
        return Err(invalid(format!("{file}: top-level '{key}' must be a list")));
    };
    let mut seen = BTreeSet::new();
    for entry in entries {
        let entry = entry
            .as_object()
            .ok_or_else(|| invalid(format!("{file}: each entry must be a mapping")))?;
        check_fields(file, entry, fields)?;
        let name = text(&entry["name"]);
        if !seen.insert(name.clone()) {
            let name = python_repr_str(&name);
            return Err(invalid(format!("{file}: duplicate {what} name {name}")));
        }
    }
    Ok(entries.clone())
}

fn check_fields(file: &str, entry: &Map<String, Value>, fields: &[&str]) -> Result<(), Fail> {
    match fields.iter().find(|field| !entry.contains_key(**field)) {
        None => Ok(()),
        Some(field) => Err(invalid(format!(
            "{file}: missing required field '{field}' in entry {}",
            python_repr(&Value::Object(entry.clone()))
        ))),
    }
}

pub(super) fn load_phases(source: Source) -> Result<Vec<Phase>, Fail> {
    let entries = entries(
        source,
        "phases",
        "phase",
        &["name", "kill_chain_order", "kind"],
    )?;
    entries
        .iter()
        .map(|entry| {
            let (name, kind) = (text(&entry["name"]), text(&entry["kind"]));
            if !matches!(kind.as_str(), "tactic" | "domain" | "meta") {
                return Err(invalid(format!(
                    "{}: phase {} has unknown kind {} (expected tactic|domain|meta)",
                    source.0,
                    python_repr_str(&name),
                    python_repr_str(&kind)
                )));
            }
            let order = entry["kill_chain_order"].as_i64().ok_or_else(|| {
                invalid(format!("{}: kill_chain_order must be an integer", source.0))
            })?;
            Ok(Phase { name, order, kind })
        })
        .collect()
}

pub(super) fn load_asset_types(source: Source, phases: &[Phase]) -> Result<Vec<AssetType>, Fail> {
    let entries = entries(source, "asset_types", "asset type", &["name", "category"])?;
    let assets: Vec<_> = entries
        .iter()
        .map(|entry| AssetType {
            name: text(&entry["name"]),
            category: text(&entry["category"]),
            phases: match entry.get("phases") {
                Some(Value::Array(phases)) => phases.iter().map(text).collect(),
                Some(phase) if truthy(phase) => vec![text(phase)],
                _ => Vec::new(),
            },
        })
        .collect();
    for asset in &assets {
        let name = python_repr_str(&asset.name);
        if asset.category != "root" && !assets.iter().any(|other| other.name == asset.category) {
            return Err(invalid(format!(
                "{}: asset type {name} points at category {} which is not declared as an asset type",
                source.0,
                python_repr_str(&asset.category)
            )));
        }
        if let Some(phase) = asset.phases.iter().find(|phase| !known(phases, phase)) {
            return Err(invalid(format!(
                "{}: asset type {name} references unknown phase {}",
                source.0,
                python_repr_str(phase)
            )));
        }
    }
    Ok(assets)
}

fn known(phases: &[Phase], name: &str) -> bool {
    phases.iter().any(|phase| phase.name == name)
}

pub(super) fn load_mocs(source: Source, phases: &[Phase]) -> Result<Vec<Moc>, Fail> {
    let entries = entries(
        source,
        "mocs",
        "MoC",
        &["name", "parent_phase", "description"],
    )?;
    entries
        .iter()
        .map(|entry| {
            let moc = Moc {
                name: text(&entry["name"]),
                parent_phase: text(&entry["parent_phase"]),
                description: text(&entry["description"]),
            };
            if known(phases, &moc.parent_phase) {
                return Ok(moc);
            }
            Err(invalid(format!(
                "{}: MoC {} references unknown parent_phase {}",
                source.0,
                python_repr_str(&moc.name),
                python_repr_str(&moc.parent_phase)
            )))
        })
        .collect()
}

/// MoC names by their parent phase.
pub(super) fn mocs_by_phase() -> Result<HashMap<String, Vec<String>>, Fail> {
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for moc in load_mocs(MOCS, &load_phases(PHASES)?)? {
        grouped.entry(moc.parent_phase).or_default().push(moc.name);
    }
    Ok(grouped)
}

/// Adds the seed nodes, and the edges that join them to phases.
pub(super) fn emit_all(graph: &mut Graph) -> Result<(), Fail> {
    let phases = load_phases(PHASES)?;
    for phase in &phases {
        let properties =
            json!({"name": phase.name, "kill_chain_order": phase.order, "kind": phase.kind});
        graph.nodes.push(Node::new("Phase", "name", properties));
    }
    for asset in load_asset_types(ASSET_TYPES, &phases)? {
        let node = End::named("AssetType", &asset.name);
        if asset.category != "root" {
            let category = End::named("AssetType", &asset.category);
            graph.connect(category, "HAS_SUBTYPE", node.clone());
        }
        for phase in &asset.phases {
            graph.connect(node.clone(), "ENGAGED_VIA", End::named("Phase", phase));
        }
        let properties = json!({"name": asset.name, "category": asset.category});
        graph.nodes.push(Node::new("AssetType", "name", properties));
    }
    for moc in load_mocs(MOCS, &phases)? {
        graph.connect(
            End::named("MoC", &moc.name),
            "BELONGS_TO_PHASE",
            End::named("Phase", &moc.parent_phase),
        );
        let properties = json!({
            "name": moc.name,
            "parent_phase": moc.parent_phase,
            "description": moc.description,
        });
        graph.nodes.push(Node::new("MoC", "name", properties));
    }
    Ok(())
}
