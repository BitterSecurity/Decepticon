//! The bounded OPPLAN status block shown to the model on each turn.

use serde_json::Value;

fn field(row: &Value, key: &str, default: &str) -> String {
    match row.get(key) {
        None => default.into(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Null) => "None".into(),
        Some(value) => value.to_string(),
    }
}

fn status(row: &Value) -> &str {
    row.get("status").and_then(Value::as_str).unwrap_or("")
}

fn priority(row: &Value) -> i64 {
    row.get("priority").and_then(Value::as_i64).unwrap_or(999)
}

fn marker(status: &str) -> &str {
    match status {
        "completed" => "COMPLETED",
        "blocked" => "BLOCKED",
        "cancelled" => "CANCELLED",
        "in-progress" => ">>IN-PROGRESS<<",
        "pending" => "pending",
        other => other,
    }
}

fn table_row(row: &Value) -> String {
    let owner = row.get("owner").and_then(Value::as_str).unwrap_or("");
    format!(
        "| {} | {} | {} | {} | {} | {} |",
        field(row, "id", "?"),
        field(row, "phase", "?"),
        field(row, "title", "?"),
        marker(status(row)),
        field(row, "priority", "?"),
        if owner.is_empty() { "-" } else { owner },
    )
}

/// Format the Python OPPLAN battle tracker. `max_rows` bounds terminal rows;
/// active and blocked work remains visible even when it exceeds the budget.
pub fn format_status(
    objectives: &[Value],
    engagement_name: &str,
    threat_profile: &str,
    status_ready_ids: Option<&[String]>,
    max_rows: isize,
) -> String {
    let count = |wanted| {
        objectives
            .iter()
            .filter(|row| status(row) == wanted)
            .count()
    };
    let completed = count("completed");
    let blocked = count("blocked");
    let in_progress = count("in-progress");
    let pending = count("pending");
    let cancelled = count("cancelled");

    let mut sorted: Vec<_> = objectives.iter().collect();
    sorted.sort_by_key(|row| priority(row));
    let next = sorted.iter().copied().find(|row| {
        if let Some(ready) = status_ready_ids {
            row.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| ready.iter().any(|candidate| candidate == id))
        } else {
            matches!(status(row), "pending" | "in-progress")
        }
    });
    let mut progress = format!(
        "Progress: {completed}/{} completed, {blocked} blocked, {in_progress} in-progress, {pending} pending",
        objectives.len()
    );
    if cancelled > 0 {
        progress.push_str(&format!(", {cancelled} cancelled"));
    }
    let mut lines = vec![
        "<OPPLAN_STATUS>".into(),
        format!("Engagement: {engagement_name}"),
        format!("Threat Profile: {threat_profile}"),
        progress,
    ];
    if let Some(ready) = status_ready_ids {
        lines.push(format!(
            "Status-ready candidates: {} (RoE and evidence not checked)",
            if ready.is_empty() {
                "none".into()
            } else {
                ready.join(", ")
            }
        ));
    }
    lines.extend([
        String::new(),
        "| ID | Phase | Title | Status | Priority | Owner |".into(),
        "|---|---|---|---|---|---|".into(),
    ]);
    let (terminal, active): (Vec<_>, Vec<_>) = sorted
        .into_iter()
        .partition(|row| matches!(status(row), "completed" | "cancelled"));
    lines.extend(active.iter().map(|row| table_row(row)));
    let budget = (max_rows.max(0) as usize).saturating_sub(active.len());
    lines.extend(terminal.iter().take(budget).map(|row| table_row(row)));
    let hidden = terminal.len().saturating_sub(budget);
    if hidden > 0 {
        lines.push(format!(
            "| … | … | _{hidden} more terminal objectives_ | … | … | … |"
        ));
    }
    lines.push(String::new());
    if let Some(next) = next {
        lines.push(format!(
            "**Next**: {} — {}",
            field(next, "id", "None"),
            field(next, "title", "None")
        ));
        let mitre = next
            .get("mitre")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|joined| !joined.is_empty())
            .unwrap_or_else(|| "n/a".into());
        lines.push(format!(
            "  Phase: {} | MITRE: {mitre} | OPSEC: {} | C2: {}",
            field(next, "phase", "None"),
            field(next, "opsec", "standard"),
            field(next, "c2_tier", "interactive")
        ));
        if let Some(criteria) = next.get("acceptance_criteria").and_then(Value::as_array)
            && !criteria.is_empty()
        {
            lines.push("  Acceptance Criteria:".into());
            lines.extend(
                criteria
                    .iter()
                    .map(|criterion| format!("    - [ ] {}", criterion.as_str().unwrap_or(""))),
            );
        }
    } else if !objectives.is_empty() && completed == objectives.len() {
        lines.push("**ALL OBJECTIVES COMPLETE** — Generate final engagement report.".into());
    } else if objectives.is_empty() {
        lines.push("**No objectives defined** — Add objectives to begin the engagement.".into());
    } else {
        lines.push("**No actionable objectives** — Review blocked items for retry.".into());
    }
    lines.push("</OPPLAN_STATUS>".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests;
