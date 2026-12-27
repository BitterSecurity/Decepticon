//! Binary triage, script generation, Ghidra and REA tools.

pub(crate) mod binary;
mod ghidra;
mod ghidra_headless;
pub(crate) mod packer;
pub mod rea;
mod rop;
mod scripts;
pub(crate) mod strings;
pub(crate) mod symbols;

use std::path::Path;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use crate::python_file::{caught, python_path, read_bytes};
use crate::python_text::splitlines;
use crate::python_tool::{error_json, pretty, python_error, python_tool, strip, text_arg};

/// Categories shown when no filter is given, at most `PER_CATEGORY` of each.
const SHOWN_CATEGORIES: &[&str] = &[
    "url", "ip", "path", "crypto", "secret", "version", "import", "format",
];
const PER_CATEGORY: usize = 50;
const FILTERED: usize = 200;
const DEFAULT_SCRIPT_NAME: &str = "decepticon_recon.py";

fn int_arg(args: &Map<String, Value>, name: &str, default: i64) -> i64 {
    args.get(name).and_then(Value::as_i64).unwrap_or(default)
}

fn call(name: &str, _: Option<&Path>, args: &Map<String, Value>) -> Result<String, Fail> {
    let path = text_arg(args, "path", "");
    let binary = text_arg(args, "binary", "");
    let reply = match name {
        "bin_identify" => Ok(binary::identify_binary(path)?.to_json()),
        "bin_strings" => strings_report(path, args),
        "bin_packer" => {
            read_bytes(&python_path(path)).map(|blob| packer::detect_packer(&blob).to_json())
        }
        "bin_rop" => rop_report(path, args),
        "bin_symbols_report" => {
            let names: Vec<_> = splitlines(text_arg(args, "symbols", ""))
                .into_iter()
                .map(strip)
                .filter(|name| !name.is_empty())
                .collect();
            Ok(symbols::summarize_symbols(&names).to_json())
        }
        "bin_ghidra_script" => {
            let script_name = text_arg(args, "script_name", DEFAULT_SCRIPT_NAME);
            let source = scripts::ghidra_recon_script(binary, script_name);
            Ok(json!({"path": script_name, "source": source}))
        }
        "bin_r2_script" => Ok(json!({"source": scripts::r2_recon_script(binary)})),
        _ => return Err(python_error("ValueError", format!("unknown tool: {name}"))),
    };
    match reply {
        Ok(reply) => Ok(pretty(&reply)),
        Err(error) => caught(error, &[]).map(error_json),
    }
}

fn strings_report(path: &str, args: &Map<String, Value>) -> Result<Value, Fail> {
    let filter = text_arg(args, "category_filter", "");
    let blob = read_bytes(&python_path(path))?;
    let found = strings::extract_strings(&blob, int_arg(args, "min_length", 5))?;
    let total = found.len();
    let groups = strings::group_by_category(found);
    let (categories, limit) = if filter.is_empty() {
        (SHOWN_CATEGORIES.to_vec(), PER_CATEGORY)
    } else if groups.contains_key(filter) {
        (vec![filter], FILTERED)
    } else {
        return Ok(json!({"count": 0, "strings": []}));
    };
    let shown: Vec<_> = categories
        .iter()
        .filter_map(|category| groups.get(*category))
        .flat_map(|group| group.iter().take(limit))
        .map(strings::ExtractedString::to_json)
        .collect();
    let counts: Map<_, _> = groups
        .iter()
        .map(|(category, group)| ((*category).into(), json!(group.len())))
        .collect();
    Ok(json!({"total": total, "category_counts": counts, "strings": shown}))
}

/// The length of Python's `items[:limit]`; a negative limit counts from the end.
fn slice_length(length: usize, limit: i64) -> usize {
    let distance = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
    if limit < 0 {
        length.saturating_sub(distance)
    } else {
        length.min(distance)
    }
}

fn rop_report(path: &str, args: &Map<String, Value>) -> Result<Value, Fail> {
    let data = read_bytes(&python_path(path))?;
    let mut gadgets = rop::find_rop_gadgets(&data, int_arg(args, "max_length", 10));
    let pattern = text_arg(args, "pattern_hex", "");
    if !pattern.is_empty() {
        gadgets = rop::filter_gadgets_by_pattern(gadgets, pattern)?;
    }
    gadgets.truncate(slice_length(gadgets.len(), int_arg(args, "limit", 200)));
    let gadgets: Vec<_> = gadgets.iter().map(rop::RopGadget::to_json).collect();
    Ok(json!({"count": gadgets.len(), "gadgets": gadgets}))
}

fn triage_tools() -> Vec<ToolRef> {
    vec![
        python_tool(
            "bin_identify",
            "Parse a binary's header and return format, arch, bitness, NX/PIE, entry point.",
            &[("path", None)],
            call,
        ),
        python_tool(
            "bin_strings",
            "Extract and classify strings from a binary.\n\nCategories: url, ip, email, path, crypto, version, format, secret,\nimport, text. Pass ``category_filter`` to narrow output.",
            &[
                ("path", None),
                ("min_length", Some(json!(5))),
                ("category_filter", Some(json!(""))),
            ],
            call,
        ),
        python_tool(
            "bin_packer",
            "Compute entropy and match packer signatures against a binary.",
            &[("path", None)],
            call,
        ),
        python_tool(
            "bin_rop",
            "Scan for ROP gadgets (bytes ending in a RET opcode).\n\nNot a disassembler — returns raw byte sequences for the agent to\nfeed into Ropper / ROPgadget. ``pattern_hex`` filters to gadgets\ncontaining the given hex substring.",
            &[
                ("path", None),
                ("max_length", Some(json!(10))),
                ("limit", Some(json!(200))),
                ("pattern_hex", Some(json!(""))),
            ],
            call,
        ),
        python_tool(
            "bin_symbols_report",
            "Classify a newline-separated list of symbol names into risk buckets.\n\nAccepts output from ``nm``, ``objdump -T``, ``readelf -Ws``, etc.",
            &[("symbols", None)],
            call,
        ),
    ]
}

/// Every reversing tool except the REA ones, which need a running workload.
pub fn tools() -> Vec<ToolRef> {
    let mut tools = triage_tools();
    tools.extend([
        python_tool(
            "bin_ghidra_script",
            "Emit a Ghidra headless recon script body the agent can write to disk.",
            &[
                ("binary", None),
                ("script_name", Some(json!(DEFAULT_SCRIPT_NAME))),
            ],
            call,
        ),
        python_tool(
            "bin_r2_script",
            "Emit a radare2 recon script body the agent can feed via ``r2 -i``.",
            &[("binary", None)],
            call,
        ),
    ]);
    tools.extend(ghidra::tools());
    tools
}

#[cfg(test)]
mod service;
#[cfg(test)]
mod tests;
