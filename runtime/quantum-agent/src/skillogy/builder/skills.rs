//! `SKILL.md` files as `Skill` nodes and their edges.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};
use serde_yaml::Mapping;
use sha2::{Digest, Sha256};

use super::model::{End, Graph, Node};
use super::relations;
use super::seeds::{mocs_by_phase, text};
use crate::python_file::universal_newlines;
use crate::python_tool::{python_error, strip, truthy};
use crate::python_value::python_repr_str;
use crate::skill_audit::{
    MitreMatrix, classify_mitre_id, coerce_mitre_list, collect_skill_files, parse_frontmatter,
    resolve_subdomain,
};

/// What every `Skill` node of one build shares.
struct Build<'a> {
    root: &'a Path,
    commit_sha: &'a str,
    built_at: &'a str,
    mocs: HashMap<String, Vec<String>>,
}

/// State across the files of one build.
#[derive(Default)]
struct Seen {
    names: BTreeSet<String>,
    tags: HashSet<String>,
    relations: Vec<(String, Value, PathBuf)>,
}

fn failed(path: &Path, message: impl std::fmt::Display) -> Fail {
    python_error("RuntimeError", format!("{}: {message}", path.display()))
}

fn json_value(value: Option<&serde_yaml::Value>) -> Value {
    value
        .and_then(|value| serde_json::to_value(value).ok())
        .unwrap_or(Value::Null)
}

/// Python `str(map.get(key) or "").strip()`.
fn field(map: &Mapping, key: &str) -> String {
    let value = json_value(map.get(key));
    if truthy(&value) {
        strip(&text(&value)).to_owned()
    } else {
        String::new()
    }
}

/// The trimmed value if it is a string, else nothing.
fn string_field(map: &Mapping, key: &str) -> String {
    map.get(key)
        .and_then(serde_yaml::Value::as_str)
        .map_or(String::new(), |value| strip(value).to_owned())
}

/// Python's frontmatter pattern takes the white space after the closing fence
/// up to the last line break before the text, so the body has no blank start.
fn python_body(body: &str) -> &str {
    let blank = body.len() - body.trim_start().len();
    if blank == body.len() {
        return "";
    }
    body[..blank].rfind('\n').map_or(body, |at| &body[at + 1..])
}

/// Adds every `SKILL.md` below `root`.
pub(super) fn emit(
    graph: &mut Graph,
    root: &Path,
    commit_sha: &str,
    built_at: &str,
) -> Result<(), Fail> {
    let build = Build {
        root,
        commit_sha,
        built_at,
        mocs: mocs_by_phase()?,
    };
    let mut seen = Seen::default();
    for path in collect_skill_files(root) {
        emit_skill(graph, &build, &mut seen, &path)?;
    }
    for (name, block, path) in &seen.relations {
        let edges =
            relations::edges(name, block, &seen.names).map_err(|error| failed(path, error))?;
        graph.edges.extend(edges);
    }
    Ok(())
}

/// The frontmatter and the body of a skill file.
fn read_skill(path: &Path) -> Result<(Mapping, String), Fail> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| python_error("OSError", format!("{}: {error}", path.display())))?;
    parse_frontmatter(&universal_newlines(&raw)).map_err(|error| {
        failed(
            path,
            format!(
                "frontmatter parse failed — Phase 0 validator should have caught this: {error}"
            ),
        )
    })
}

fn emit_skill(graph: &mut Graph, build: &Build, seen: &mut Seen, path: &Path) -> Result<(), Fail> {
    let (meta, body) = read_skill(path)?;
    let name = field(&meta, "name");
    let description = field(&meta, "description");
    if name.is_empty() || description.is_empty() {
        let message = "missing name or description (Phase 0 validator should have caught this)";
        return Err(failed(path, message));
    }
    if !seen.names.insert(name.clone()) {
        let name = python_repr_str(&name);
        return Err(failed(path, format!("duplicate Skill name {name}")));
    }
    let empty = Mapping::new();
    let metadata = match meta.get("metadata") {
        Some(serde_yaml::Value::Mapping(metadata)) => metadata,
        _ => &empty,
    };
    if let Some(block) = metadata.get("skillogy") {
        let block = json_value(Some(block));
        seen.relations.push((name.clone(), block, path.into()));
    }
    let subdomain = match field(metadata, "subdomain") {
        raw if raw.is_empty() => raw,
        raw => resolve_subdomain(&raw),
    };
    let mitre = coerce_mitre_list(metadata.get("mitre_attack"));
    let tags = coerce_mitre_list(metadata.get("tags"));
    connect_skill(graph, build, &name, &subdomain);
    connect_tags(graph, seen, &name, &tags);
    connect_techniques(graph, &name, &mitre);

    let mut properties = document(build, path, python_body(&body))?;
    properties["name"] = json!(name);
    properties["description"] = json!(description);
    properties["subdomain"] = json!(subdomain);
    properties["when_to_use"] = json!(string_field(metadata, "when_to_use"));
    properties["allowed_tools"] = json!(allowed_tools(&meta));
    properties["mitre_attack_raw"] = json!(mitre);
    properties["tags_raw"] = json!(tags);
    properties["aatmf_tactic_raw"] = json!(coerce_mitre_list(metadata.get("aatmf_tactic")));
    properties["upstream_ref_raw"] = json!(string_field(metadata, "upstream_ref"));
    graph.nodes.push(Node::new("Skill", "name", properties));
    Ok(())
}

/// Path, body and build properties.
fn document(build: &Build, path: &Path, body: &str) -> Result<Value, Fail> {
    let relative = path
        .strip_prefix(build.root)
        .map_err(|error| failed(path, error))?;
    let relative = relative.to_string_lossy().replace('\\', "/");
    Ok(json!({
        "path": format!("/skills/{relative}"),
        "body": body,
        "content_sha256": format!("sha256:{:x}", Sha256::digest(body)),
        "size_bytes": body.len(),
        "commit_sha": build.commit_sha,
        "built_at": build.built_at,
    }))
}

fn allowed_tools(meta: &Mapping) -> Vec<String> {
    let dashed = meta
        .get("allowed-tools")
        .filter(|value| truthy(&json_value(Some(value))));
    coerce_mitre_list(dashed.or_else(|| meta.get("allowed_tools")))
}

/// Joins a skill to its phase, and to the phase's MoC if there is exactly one.
fn connect_skill(graph: &mut Graph, build: &Build, name: &str, subdomain: &str) {
    if subdomain.is_empty() {
        return;
    }
    let skill = End::named("Skill", name);
    graph.connect(skill.clone(), "IN_PHASE", End::named("Phase", subdomain));
    if let Some([moc]) = build.mocs.get(subdomain).map(Vec::as_slice) {
        graph.connect(skill, "BELONGS_TO", End::named("MoC", moc));
    }
}

fn connect_tags(graph: &mut Graph, seen: &mut Seen, name: &str, tags: &[String]) {
    for tag in tags {
        if seen.tags.insert(tag.clone()) {
            let properties = json!({"name": tag});
            graph.nodes.push(Node::new("Tag", "name", properties));
        }
        let skill = End::named("Skill", name);
        graph.connect(skill, "TAGGED", End::named("Tag", tag));
    }
}

/// Only Enterprise ids have `Technique` nodes to point at.
fn connect_techniques(graph: &mut Graph, name: &str, ids: &[String]) {
    for id in ids {
        if classify_mitre_id(id) == Some(MitreMatrix::EnterpriseOrMobile) {
            let technique = End::new("Technique", "id", id);
            graph.connect(End::named("Skill", name), "IMPLEMENTS", technique);
        }
    }
}
