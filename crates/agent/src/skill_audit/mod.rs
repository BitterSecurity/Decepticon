//! Native Rust port of `decepticon.skill_audit` and `decepticon.capabilities.contracts`.
//!
//! Validates `SKILL.md` YAML frontmatter, canonical subdomains, MITRE ATT&CK /
//! ATLAS IDs, offensive skill attribution, duplicate skill names, and optional
//! specialist `capability_contract` metadata across a skill corpus.

pub mod aliases;
pub mod canonical;
pub mod contracts;
pub mod frontmatter;
pub mod mitre;
pub mod path_kind;
pub mod rules;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use aliases::{SUBDOMAIN_ALIASES, resolve_subdomain};
pub use canonical::{SUBDOMAINS_YAML, canonical_subdomains, parse_canonical_subdomains};
pub use contracts::{
    CapabilityContract, CapabilityLane, ContractIssue, DiscoveredContract, ScopeClass,
    discover_contracts, parse_contract_value, validate_contract_metadata,
};
pub use frontmatter::{FrontmatterParseError, parse_frontmatter};
pub use mitre::{MitreMatrix, classify_mitre_id, coerce_mitre_list};
pub use path_kind::is_offensive_path;
pub use rules::{RuleId, Violation, validate_skill_file};

/// Process exit codes matching `python -m decepticon.skill_audit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AuditExitCode {
    Ok = 0,
    ViolationsFound = 1,
    UsageError = 2,
}

impl From<AuditExitCode> for std::process::ExitCode {
    fn from(code: AuditExitCode) -> Self {
        Self::from(code as u8)
    }
}

/// Result of scanning a skill corpus root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusReport {
    pub files_scanned: usize,
    pub violations: Vec<Violation>,
}

/// Recursively collect all `SKILL.md` files under `root`, sorted deterministically.
pub(crate) fn collect_skill_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_skill_files_inner(root, &mut files);
    files.sort();
    files
}

fn collect_skill_files_inner(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_skill_files_inner(&path, out);
        } else if path.file_name().is_some_and(|name| name == "SKILL.md") {
            out.push(path);
        }
    }
}

/// Walk every `SKILL.md` under `root` and collect per-file and corpus-level violations.
pub fn scan_corpus(root: &Path) -> CorpusReport {
    let mut files_scanned = 0;
    let mut violations = Vec::new();
    let mut name_index: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for skill_md in collect_skill_files(root) {
        files_scanned += 1;
        let path_str = skill_md.display().to_string();
        let text = match std::fs::read_to_string(&skill_md) {
            Ok(content) => content,
            Err(err) => {
                violations.push(Violation::new(
                    path_str,
                    RuleId::ParseError,
                    format!("failed to read file: {err}"),
                ));
                continue;
            }
        };

        violations.extend(validate_skill_file(&path_str, &text));

        // Index frontmatter name for R-duplicate-name.
        if let Some(name) = extract_frontmatter_name(&text) {
            name_index.entry(name).or_default().push(path_str);
        }
    }

    for (name, paths) in name_index {
        if paths.len() > 1 {
            for p in &paths {
                let others: Vec<&str> = paths
                    .iter()
                    .filter(|other| *other != p)
                    .map(String::as_str)
                    .collect();
                violations.push(Violation::new(
                    p.clone(),
                    RuleId::DuplicateName,
                    format!(
                        "frontmatter name '{name}' also appears in: {}",
                        others.join(", ")
                    ),
                ));
            }
        }
    }

    CorpusReport {
        files_scanned,
        violations,
    }
}

fn extract_frontmatter_name(text: &str) -> Option<String> {
    let mut in_frontmatter = false;
    for line in text.lines() {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped == "---" {
            if !in_frontmatter {
                in_frontmatter = true;
                continue;
            }
            break;
        }
        if !in_frontmatter {
            break;
        }
        if let Some(rest) = stripped.strip_prefix("name:") {
            let name = rest.trim().trim_matches(|c| c == '\'' || c == '"');
            if !name.is_empty() {
                return Some(name.to_owned());
            }
            break;
        }
    }
    None
}

/// Format a human-readable report matching `python -m decepticon.skill_audit`.
pub fn format_report(report: &CorpusReport) -> String {
    let mut lines: Vec<String> = report
        .violations
        .iter()
        .map(|v| format!("{} {}: {}", v.rule_id.as_str(), v.path, v.detail))
        .collect();
    lines.push(format!(
        "-- {} files scanned, {} violations",
        report.files_scanned,
        report.violations.len()
    ));
    lines.join("\n")
}
