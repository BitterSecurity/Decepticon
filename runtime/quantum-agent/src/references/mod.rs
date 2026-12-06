//! Local reference catalogs and their agent tools.

pub mod analyst;
pub mod catalog;
mod corpus;
pub mod fetch;
pub mod h1;
pub mod hydrate;
pub mod killchain;
pub mod methodology;
pub mod oneliners;
pub mod payloads;
pub mod poc;

use std::path::{Path, PathBuf};

use quantum_agent_harness::prelude::ToolRef;

fn default_cache_root() -> Option<PathBuf> {
    std::env::var_os("DECEPTICON_REFERENCES_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".decepticon/references"))
        })
}

pub(super) fn confined_repo(root: Option<&Path>, slug: &str) -> Option<PathBuf> {
    let root = root.map(Path::to_path_buf).or_else(default_cache_root)?;
    let root = root.canonicalize().ok()?;
    let repo = root.join(slug).canonicalize().ok()?;
    repo.starts_with(&root).then_some(repo)
}

pub(super) fn selected_len(total: usize, limit: i64) -> usize {
    if limit < 0 {
        total.saturating_sub(limit.unsigned_abs().min(usize::MAX as u64) as usize)
    } else {
        total.min(limit as usize)
    }
}

pub fn tools_for_role(role: &str) -> Vec<ToolRef> {
    if role == "analyst" {
        return vec![
            analyst::list_tool(),
            analyst::suggest_tool(),
            analyst::topic_tool(),
            analyst::fetch_tool(),
            analyst::status_tool(),
            analyst::grep_tool(),
            payloads::tool(),
            payloads::classes_tool(),
            poc::tool(),
            h1::tool(),
            oneliners::tool(),
            killchain::tool(),
            killchain::suggest_tool(),
            methodology::tool(),
            analyst::hydrate_tool(),
        ];
    }
    if role == "recon" {
        return vec![oneliners::tool(), killchain::tool()];
    }
    if role == "phisher" {
        return vec![payloads::tool(), methodology::tool(), killchain::tool()];
    }
    if role == "osint_operator" {
        return vec![payloads::tool(), methodology::tool()];
    }
    let mut tools = killchain::tools_for_role(role);
    if role == "exploit" {
        tools.push(poc::tool());
    }
    if matches!(
        role,
        "exploit"
            | "supply_chain_operator"
            | "mobile_operator"
            | "iot_operator"
            | "ics_operator"
            | "forensicator"
            | "wireless_operator"
    ) {
        tools.push(methodology::tool());
    }
    if matches!(
        role,
        "exploit"
            | "supply_chain_operator"
            | "mobile_operator"
            | "iot_operator"
            | "ics_operator"
            | "forensicator"
    ) {
        tools.push(payloads::tool());
    }
    tools
}
