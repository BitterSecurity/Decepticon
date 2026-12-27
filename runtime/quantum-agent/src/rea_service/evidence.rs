//! Checks of REA results, and the Evidence files of a run.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::files::replace;
use super::mcp::CallResult;
use crate::python_file::{os_fail, read_bytes};
use crate::python_json::{dumps_ascii, loads, loads_bytes};
use crate::python_tool::{object, python_error, type_name};
use crate::python_value::iterate;

const MAX_PROCEDURES: usize = 64;

fn invalid(message: &str) -> Fail {
    python_error("ValueError", message)
}

fn failed(message: &str) -> Fail {
    python_error("RuntimeError", message)
}

/// `value.get(name, {})`, which fails when `value` is not an object.
pub(super) fn member(value: &Value, name: &str) -> Result<Value, Fail> {
    let found = object(value)?.get(name).cloned();
    Ok(found.unwrap_or_else(|| json!({})))
}

/// The first text block that holds a JSON object.
pub(super) fn result_text(result: &CallResult) -> Result<Value, Fail> {
    result
        .texts()
        .filter_map(|text| loads(text).ok())
        .find(Value::is_object)
        .ok_or_else(|| invalid("REA returned no JSON result"))
}

/// The procedure addresses of a trace, and every Evidence record it refers to.
pub(super) fn trace_references(
    evidence: &Value,
    source_sha256: &str,
) -> Result<(Vec<String>, HashSet<String>), Fail> {
    let digest = member(&member(evidence, "subject")?, "digest")?;
    let sha256 = object(&digest)?.get("sha256");
    let graph = evidence.get("normalized_result");
    let graph = graph.filter(|graph| {
        sha256.and_then(Value::as_str) == Some(source_sha256)
            && evidence.get("operation").and_then(Value::as_str) == Some("trace_native_values")
            && graph.is_object()
    });
    let graph = graph.ok_or_else(|| invalid("REA trace source or graph is invalid"))?;
    let addresses = procedure_addresses(graph)?;
    let mut references = row_references(graph)?;
    let links = match evidence.get("evidence_links") {
        Some(links) => iterate(links)?,
        None => Vec::new(),
    };
    for link in links {
        let link = link.as_str();
        let link = link.ok_or_else(|| invalid("REA trace Evidence link is invalid"))?;
        references.insert(link.to_owned());
    }
    Ok((addresses, references))
}

fn procedure_addresses(graph: &Value) -> Result<Vec<String>, Fail> {
    let procedures = graph.get("procedures").and_then(Value::as_array);
    let procedures = procedures
        .filter(|rows| (1..=MAX_PROCEDURES).contains(&rows.len()))
        .ok_or_else(|| invalid("REA trace procedure list is invalid"))?;
    let mut addresses: Vec<String> = Vec::new();
    for procedure in procedures {
        let address = procedure.get("address").and_then(Value::as_str);
        let address = address.ok_or_else(|| invalid("REA trace procedure is invalid"))?;
        if !addresses.iter().any(|known| known == address) {
            addresses.push(address.to_owned());
        }
    }
    Ok(addresses)
}

fn row_references(graph: &Value) -> Result<HashSet<String>, Fail> {
    let mut references = HashSet::new();
    for field in ["procedures", "nodes", "edges"] {
        let Some(rows) = graph.get(field) else {
            continue;
        };
        let rows = rows.as_array();
        for row in rows.ok_or_else(|| invalid("REA trace references are invalid"))? {
            let id = row.get("evidence_id").and_then(Value::as_str);
            let id = id.ok_or_else(|| invalid("REA trace Evidence reference is invalid"))?;
            references.insert(id.to_owned());
        }
    }
    Ok(references)
}

/// The number of records in an exported bundle that holds all `required` ones.
fn check_bundle(body: &[u8], required: &HashSet<String>) -> Result<usize, Fail> {
    let bundle = loads_bytes(body)?;
    let records = bundle.get("records").and_then(Value::as_array);
    let records = records.ok_or_else(|| invalid("REA Evidence bundle is invalid"))?;
    let mut ids = HashSet::new();
    for record in records.iter().filter_map(Value::as_object) {
        match record.get("evidence_id") {
            Some(id @ (Value::Array(_) | Value::Object(_))) => {
                let message = format!("unhashable type: '{}'", type_name(id));
                return Err(python_error("TypeError", message));
            }
            Some(Value::String(id)) => ids.insert(id.as_str()),
            _ => false,
        };
    }
    if required.iter().any(|id| !ids.contains(id.as_str())) {
        return Err(failed(
            "REA trace source Evidence is missing from the bundle",
        ));
    }
    Ok(records.len())
}

/// Stores an exported bundle under its digest and gives the manifest of the run.
pub(super) fn store(
    body: &[u8],
    required: &HashSet<String>,
    output: &Path,
    run_id: &str,
    source_sha256: &str,
) -> Result<Value, Fail> {
    let record_count = check_bundle(body, required)?;
    let digest = format!("{:x}", Sha256::digest(body));
    let name = format!("evidence-{digest}.json");
    let artifact = output.join(&name);
    if !artifact.exists() {
        replace(&artifact, body)?;
    } else if read_bytes(&artifact)? != body {
        return Err(failed("REA Evidence digest collision"));
    }
    let manifest = json!({
        "runId": run_id,
        "sourceSha256": source_sha256,
        "reaPackageVersion": "6.3.0",
        "evidenceBundle": name,
        "evidenceSha256": digest,
        "evidenceBytes": body.len(),
        "evidencePath": artifact.to_string_lossy(),
        "recordCount": record_count,
    });
    let mut sorted = manifest.clone();
    sorted.sort_all_objects();
    replace(
        &output.join("manifest.json"),
        dumps_ascii(&sorted).as_bytes(),
    )?;
    Ok(manifest)
}

/// Creates the output directory of a run, which must stay in the workspace.
pub(super) fn output_directory(workspace: &Path, run_id: &str) -> Result<std::path::PathBuf, Fail> {
    let output = workspace.join(".analysis").join("rea").join(run_id);
    fs::create_dir_all(&output).map_err(|error| os_fail(&error, &output))?;
    let real = fs::canonicalize(&output).map_err(|error| os_fail(&error, &output))?;
    if !real.starts_with(workspace) {
        return Err(invalid("REA Evidence output escaped the workspace"));
    }
    Ok(output)
}
