//! Coverage recorded on `info_entry` artifacts, and its check at search closure.

use std::collections::HashSet;

use serde_json::Value;

use crate::artifact::{Artifact, ArtifactDraft, ArtifactKind, ArtifactRegistry};

const OPEN_OUTCOME: &str = "needs_follow_up";
const OUTCOMES: [&str; 5] = [
    "reported",
    "no_issue_found",
    "ruled_out",
    "not_applicable",
    OPEN_OUTCOME,
];
const MAX_LISTED: usize = 12;

/// Rejects a malformed `metadata.coverage` on a new or edited info entry.
/// Runs on writes only, so registries saved before this check still load.
pub(crate) fn check_coverage_metadata(draft: &ArtifactDraft) -> Result<(), String> {
    if draft.kind != ArtifactKind::InfoEntry {
        return Ok(());
    }
    let Some(coverage) = draft.metadata.get("coverage") else {
        return Ok(());
    };
    let text = |key| {
        coverage
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let outcome = text("outcome").filter(|outcome| OUTCOMES.contains(outcome));
    let (Some(_), Some(_), Some(outcome)) = (text("surface"), text("risk_area"), outcome) else {
        return Err(format!(
            "metadata.coverage on an info_entry must be an object with non-empty surface and risk_area strings and an outcome of {}",
            OUTCOMES.join(", ")
        ));
    };
    if !matches!(outcome, "reported" | "no_issue_found") && draft.body.trim().is_empty() {
        return Err(format!(
            "Coverage outcome {outcome} needs its evidence or reason in the entry body"
        ));
    }
    Ok(())
}

fn is_open(draft: &ArtifactDraft) -> bool {
    draft
        .metadata
        .get("coverage")
        .and_then(|coverage| coverage.get("outcome"))
        .is_some_and(|outcome| outcome == OPEN_OUTCOME)
}

fn missing_from_report(item: &Artifact, reported: &HashSet<String>) -> Option<&'static str> {
    let committed = item.revisions.last().map(|revision| &revision.draft);
    if item.draft.kind != ArtifactKind::InfoEntry
        || !(is_open(&item.draft) || committed.is_some_and(is_open))
    {
        return None;
    }
    if committed != Some(&item.draft) {
        return Some("uncommitted");
    }
    (!reported.contains(&item.document_uuid.to_string())).then_some("latest revision not linked")
}

/// Requires the report to link every coverage entry that still needs follow-up.
/// `reported` holds the UUIDs the report links at their latest revision.
pub(crate) fn check_open_coverage(
    registry: &ArtifactRegistry,
    reported: &HashSet<String>,
) -> Result<(), String> {
    let missing: Vec<String> = registry
        .artifacts
        .values()
        .filter_map(|item| {
            missing_from_report(item, reported)
                .map(|problem| format!("{} {} ({problem})", item.label, item.document_uuid))
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let shown = &missing[..missing.len().min(MAX_LISTED)];
    let more = match missing.len() - shown.len() {
        0 => String::new(),
        remaining => format!("; {remaining} more: inspect_artifacts to list them"),
    };
    Err(format!(
        "The assessment report omits {} coverage entry(ies) that need follow-up: {}{more}. Finish the test and update the entry, or link its latest committed revision from the report. Commit the changes, then retry finalize_search.",
        missing.len(),
        shown.join(", ")
    ))
}
