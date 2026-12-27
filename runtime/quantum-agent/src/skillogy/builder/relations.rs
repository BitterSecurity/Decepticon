//! Declared skill-to-skill relations (`metadata.skillogy` in a `SKILL.md`).

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::model::{Edge, End};
use crate::python_value::python_repr;

const FIELDS: [(&str, &str, bool); 6] = [
    ("requires", "REQUIRES", false),
    ("validated_by", "VALIDATED_BY", false),
    ("composes_with", "COMPOSES_WITH", true),
    ("specializes", "SPECIALIZES", false),
    ("alternative_to", "ALTERNATIVE_TO", true),
    ("conflicts_with", "CONFLICTS_WITH", true),
];

fn version_one(raw: &Map<String, Value>) -> bool {
    match raw.get("version") {
        Some(Value::Bool(flag)) => *flag,
        Some(version) => version.as_f64() == Some(1.0),
        None => false,
    }
}

fn valid_name(name: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    name.bytes().next().is_some_and(plain) && name.bytes().all(|byte| plain(byte) || byte == b'-')
}

/// The declared relations of one skill as edges. A symmetric relation gives an
/// edge in both directions. An unknown target fails the build.
pub(super) fn edges(
    source: &str,
    raw: &Value,
    known: &BTreeSet<String>,
) -> Result<Vec<Edge>, String> {
    let raw = raw
        .as_object()
        .filter(|raw| version_one(raw))
        .ok_or_else(|| format!("{source}: metadata.skillogy must be a v1 mapping"))?;
    let unknown: BTreeSet<_> = raw
        .keys()
        .filter(|key| *key != "version" && !FIELDS.iter().any(|(field, ..)| field == key))
        .collect();
    if !unknown.is_empty() {
        let unknown = python_repr(&unknown.into_iter().cloned().collect());
        return Err(format!("{source}: unsupported skillogy fields {unknown}"));
    }
    let mut seen = BTreeSet::new();
    let mut edges = Vec::new();
    for (field, edge_type, symmetric) in FIELDS {
        let targets = match raw.get(field) {
            None => &[][..],
            Some(Value::Array(targets)) => targets.as_slice(),
            Some(_) => return Err(format!("{source}: skillogy.{field} must be a list")),
        };
        for target in targets {
            let target = check_target(source, field, target, known, &mut seen)?;
            let (from, to) = (End::named("Skill", source), End::named("Skill", target));
            if symmetric {
                edges.push(edge(to.clone(), edge_type, from.clone()));
            }
            edges.push(edge(from, edge_type, to));
        }
    }
    Ok(edges)
}

fn edge(from: End, edge_type: &'static str, to: End) -> Edge {
    Edge {
        from,
        edge_type,
        to,
    }
}

fn check_target<'a>(
    source: &str,
    field: &str,
    target: &'a Value,
    known: &BTreeSet<String>,
    seen: &mut BTreeSet<&'a str>,
) -> Result<&'a str, String> {
    let name = target
        .as_str()
        .filter(|name| valid_name(name))
        .ok_or_else(|| {
            let target = python_repr(target);
            format!("{source}: invalid skillogy.{field} target {target}")
        })?;
    if name == source {
        return Err(format!("{source}: self-referential skillogy relation"));
    }
    if seen.contains(name) {
        return Err(format!(
            "{source}: duplicate or conflicting skillogy target {name}"
        ));
    }
    if !known.contains(name) {
        return Err(format!("{source}: unknown skillogy target {name}"));
    }
    seen.insert(name);
    Ok(name)
}
