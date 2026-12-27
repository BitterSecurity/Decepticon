//! Solidity audit tools: an offline pattern scanner, Slither ingestion and
//! Foundry test generators.

mod foundry;
pub(crate) mod patterns;
pub(crate) mod slither;

use std::path::Path;
use std::sync::Arc;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};

use crate::python_file::{caught, python_path, read_text};
use crate::python_tool::{error_json, pretty, python_error, python_tool, text_arg};
use crate::reporting::kg::run_engagement;
use crate::research::kg_record::{IngestWriter, LazyObservationStore};

/// Label for Slither writes when no engagement is active.
const LEGACY_ENGAGEMENT: &str = "legacy";
const DEFAULT_TARGET_PATH: &str = "src/Target.sol";

fn call(name: &str, _: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let target = text_arg(args, "target", "");
    let function = text_arg(args, "function", "");
    let target_path = text_arg(args, "target_path", DEFAULT_TARGET_PATH);
    let reply = match name {
        "solidity_scan" => json!(patterns::scan_solidity_source(text_arg(
            args, "source", ""
        ))?),
        "solidity_scan_file" => return scan_file(text_arg(args, "path", "")),
        "foundry_reentrancy_test" => foundry::reentrancy_test(target, function, target_path),
        "foundry_access_test" => foundry::access_control_test(target, function, target_path),
        "foundry_flashloan_test" => foundry::flashloan_test(target, target_path),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    Ok(pretty(&reply))
}

fn scan_file(path: &str) -> Result<String, Fail> {
    let source = match read_text(&python_path(path)) {
        Ok(source) => source,
        Err(error) => return caught(error, &[]).map(error_json),
    };
    let findings = patterns::scan_solidity_source(&source)?;
    Ok(pretty(&json!({
        "file": path,
        "count": findings.len(),
        "findings": findings,
    })))
}

async fn slither_ingest(
    path: &str,
    state: &Value,
    writer: &dyn IngestWriter,
) -> Result<String, Fail> {
    let data = match read_text(&python_path(path)) {
        Ok(data) => data,
        Err(error) => return caught(error, &[]).map(error_json),
    };
    let engagement = match run_engagement(state) {
        Ok(engagement) => engagement.unwrap_or_else(|| LEGACY_ENGAGEMENT.into()),
        Err(error) => return Ok(error_json(error)),
    };
    match slither::ingest_slither_json(&data, &engagement, writer).await {
        Ok(count) => Ok(pretty(&json!({"ingested": count}))),
        Err(Fail::Py("ValueError", message)) => Ok(error_json(message)),
        Err(error) => Err(error),
    }
}

fn slither_tool(writer: Arc<dyn IngestWriter>) -> ToolRef {
    tool_fn(
        "slither_ingest",
        "Ingest a Slither ``--json -`` output file into the engagement KG.\n\nWrites flow directly through ``KGStore.record_observations`` — a\nsingle atomic batch per file. Workflow: run ``slither . --json\nout.json`` then call this tool with the path to ``out.json``.",
        json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        move |args, runtime| {
            let writer = writer.clone();
            async move {
                let path = text_arg(&args, "path", "");
                slither_ingest(path, &runtime.state, writer.as_ref())
                    .await
                    .map(Value::String)
            }
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    let target_path = || ("target_path", Some(json!(DEFAULT_TARGET_PATH)));
    vec![
        python_tool(
            "solidity_scan",
            "Run offline Solidity pattern scanner.\n\nReturns findings for: reentrancy, tx.origin, delegatecall, bad randomness,\nunchecked ecrecover, proxy init, missing access control, unchecked casts,\nflash-loan callbacks, oracle abuse.\n\nArgs:\n    source: Raw Solidity source code to scan.",
            &[("source", None)],
            call,
        ),
        python_tool(
            "solidity_scan_file",
            "Read a .sol file from disk and run the pattern scanner.",
            &[("path", None)],
            call,
        ),
        slither_tool(Arc::new(LazyObservationStore::default())),
        python_tool(
            "foundry_reentrancy_test",
            "Generate a Foundry reentrancy PoC test for target.function.",
            &[("target", None), ("function", None), target_path()],
            call,
        ),
        python_tool(
            "foundry_access_test",
            "Generate a Foundry access-control bypass test for target.function.",
            &[("target", None), ("function", None), target_path()],
            call,
        ),
        python_tool(
            "foundry_flashloan_test",
            "Generate a Foundry flash-loan callback auth test for target.",
            &[("target", None), target_path()],
            call,
        ),
    ]
}

#[cfg(test)]
pub(crate) mod tests;
