//! Compares a captured proof with its negative control.

use std::path::{Path, PathBuf};

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;

use crate::python_file::read_text_lossy;
use crate::python_pattern::compile;
use crate::python_tool::strip;
use crate::research::fuzz::fuzz_classify::realpath;

/// The outcome of comparing a positive proof with its baseline control.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidenceValidation {
    pub validated: bool,
    pub success_matches: Vec<String>,
    pub negative_matches: Vec<String>,
    pub noise_matches: Vec<String>,
    pub errors: Vec<String>,
}

impl EvidenceValidation {
    fn refused(errors: Vec<String>) -> Self {
        Self {
            errors,
            ..Self::default()
        }
    }

    pub fn reason(&self) -> String {
        if self.validated {
            "positive evidence matched while the baseline did not".into()
        } else if self.errors.is_empty() {
            "evidence did not meet the promotion contract".into()
        } else {
            self.errors.join("; ")
        }
    }
}

struct Pattern<'a> {
    name: String,
    text: &'a str,
    regex: Regex,
}

fn compile_all<'a>(
    patterns: &'a [String],
    label: &str,
    errors: &mut Vec<String>,
) -> Vec<Pattern<'a>> {
    let mut compiled = Vec::new();
    for (index, text) in patterns.iter().enumerate() {
        let name = format!("{label}[{index}]");
        if strip(text).is_empty() {
            errors.push(format!("{name} must be a non-empty regex"));
            continue;
        }
        match compile(text) {
            Ok(regex) => compiled.push(Pattern { name, text, regex }),
            Err(error) => errors.push(format!("{name} is invalid: {error}")),
        }
    }
    compiled
}

/// The patterns found in `output`. A search that is given up counts as an error.
fn matches(patterns: &[Pattern], output: &str, errors: &mut Vec<String>) -> Vec<String> {
    let mut found = Vec::new();
    for pattern in patterns {
        match pattern.regex.is_match(output) {
            Ok(true) => found.push(pattern.text.to_owned()),
            Ok(false) => {}
            Err(error) => errors.push(format!("{} could not be searched: {error}", pattern.name)),
        }
    }
    found
}

/// Validates a captured proof and its negative control.
///
/// A success pattern must occur in the positive output and none of them in the
/// negative one, where a baseline pattern must occur. An invalid pattern is an
/// error and never read as plain text.
pub fn validate_evidence(
    success_output: &str,
    negative_output: &str,
    success_patterns: &[String],
    negative_patterns: &[String],
) -> EvidenceValidation {
    let mut errors = Vec::new();
    let positive = compile_all(success_patterns, "success_patterns", &mut errors);
    let baseline = compile_all(negative_patterns, "negative_patterns", &mut errors);
    if positive.is_empty() {
        errors.push("at least one success pattern is required".into());
    }
    if baseline.is_empty() {
        errors.push("at least one negative-control pattern is required".into());
    }
    if !errors.is_empty() {
        return EvidenceValidation::refused(errors);
    }
    let success_matches = matches(&positive, success_output, &mut errors);
    let negative_matches = matches(&baseline, negative_output, &mut errors);
    let noise_matches = matches(&positive, negative_output, &mut errors);
    if success_matches.is_empty() {
        errors.push("positive evidence did not match a success pattern".into());
    }
    if negative_matches.is_empty() {
        errors.push("negative control did not match a baseline pattern".into());
    }
    if !noise_matches.is_empty() {
        errors.push("negative control also matched a success pattern".into());
    }
    EvidenceValidation {
        validated: errors.is_empty(),
        success_matches,
        negative_matches,
        noise_matches,
        errors,
    }
}

fn within_workspace(root: &Path, relative: &str) -> Result<PathBuf, String> {
    if relative.starts_with('/') || Path::new(relative).is_absolute() {
        return Err("evidence paths must be workspace-relative".into());
    }
    let resolved = realpath(&root.join(relative));
    if !resolved.starts_with(root) {
        return Err("evidence path escapes the workspace".into());
    }
    Ok(resolved)
}

/// Validates two evidence files named relative to the workspace.
pub fn validate_evidence_files(
    workspace: &Path,
    success_path: &str,
    negative_path: &str,
    success_patterns: &[String],
    negative_patterns: &[String],
) -> Result<EvidenceValidation, Fail> {
    let root = realpath(workspace);
    let files = within_workspace(&root, success_path)
        .and_then(|success| Ok((success, within_workspace(&root, negative_path)?)));
    let (success, negative) = match files {
        Ok(files) => files,
        Err(error) => return Ok(EvidenceValidation::refused(vec![error])),
    };
    if success == negative {
        let error = "positive evidence and negative control must be distinct files";
        return Ok(EvidenceValidation::refused(vec![error.into()]));
    }
    let missing: Vec<_> = [
        ("positive evidence", &success),
        ("negative control", &negative),
    ]
    .into_iter()
    .filter(|(_, path)| !path.is_file())
    .map(|(label, path)| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        format!("{label} file does not exist: {name}")
    })
    .collect();
    if !missing.is_empty() {
        return Ok(EvidenceValidation::refused(missing));
    }
    Ok(validate_evidence(
        &read_text_lossy(&success)?,
        &read_text_lossy(&negative)?,
        success_patterns,
        negative_patterns,
    ))
}
