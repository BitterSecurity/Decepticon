//! Renders the diagnostics as one block of text.

use super::{PluginResolution, SessionDoctor};
use crate::hooks::agent::BudgetUsage;
use crate::js;

/// Empty text means the value is not set.
#[derive(Clone, Debug, Default)]
pub struct DoctorReport {
    pub live: Option<SessionDoctor>,
    pub version: String,
    pub engagement: String,
    pub target: String,
    pub target_type: String,
    pub authorization_confirmed: bool,
    pub workflow_id: String,
    pub workflow_version: String,
    pub planning_workflow_id: String,
    pub planning_workflow_version: String,
    pub assistant_id: String,
    pub run_state: String,
    pub model_override: String,
    pub thread_id: String,
    pub connection: String,
    pub budget_usage: Option<BudgetUsage>,
    pub plugin_resolution: Option<PluginResolution>,
}

fn or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

fn workflow_pin(id: &str, version: &str) -> String {
    if id.is_empty() {
        "default (no pin)".into()
    } else {
        format!("{id}@{}", or(version, "latest"))
    }
}

/// `*` enables every bundle; an empty allowlist enables none.
fn plugin_line(resolution: &PluginResolution) -> String {
    let enabled = if resolution.enabled.iter().any(|name| name == "*") {
        "all bundles (wildcard)".into()
    } else if resolution.enabled.is_empty() {
        "none (empty allowlist)".into()
    } else {
        resolution.enabled.join(", ")
    };
    let value = resolution.value.as_ref().filter(|value| !value.is_empty());
    let value = value.map(|value| format!(" ({value})")).unwrap_or_default();
    format!(
        "Plugins:    {enabled} · source {}{value}",
        resolution.source
    )
}

fn live_lines(live: &SessionDoctor) -> Vec<String> {
    vec![
        format!("Machine RoE: {}", live.scope),
        format!("Checkpoint: {}", live.checkpoint),
        format!("OPPLAN revision: {}", live.opplan_revision),
        format!(
            "Pinned workflows: {}",
            or(&live.workflow_pins.join(" · "), "none recorded")
        ),
        format!("Pending: {}", live.pending),
        format!("Plugin bundles: {}", live.bundles),
        format!(
            "Runtime overrides: {}",
            or(&live.controls, "defaults or not recorded")
        ),
    ]
}

fn budget(report: &DoctorReport) -> String {
    report.budget_usage.as_ref().map_or_else(
        || "no budget_warning event yet this run".into(),
        |usage| {
            let [pct, spent, cap] = [usage.pct, usage.spent, usage.cap].map(js::number);
            format!("budget {pct}% (estimated spend {spent} / {cap} USD)")
        },
    )
}

fn scope_lines(report: &DoctorReport) -> Vec<String> {
    let target_type = if report.target.is_empty() {
        "unscoped"
    } else {
        or(&report.target_type, "direct_scope")
    };
    let authorization = if report.authorization_confirmed {
        "confirmed"
    } else {
        "not confirmed"
    };
    vec![
        format!(
            "Decepticon {} · doctor (in-session, read-only)",
            report.version
        ),
        String::new(),
        format!("Engagement: {}", or(&report.engagement, "not selected")),
        format!(
            "Scope/ROE:  target {} ({target_type}) · authorization {authorization}",
            or(&report.target, "none")
        ),
        format!(
            "Workflow selection: execution {} · planning {}",
            workflow_pin(&report.workflow_id, &report.workflow_version),
            workflow_pin(
                &report.planning_workflow_id,
                &report.planning_workflow_version
            )
        ),
    ]
}

pub fn format_doctor_report(report: &DoctorReport) -> String {
    let mut lines = scope_lines(report);
    lines.extend(report.live.iter().flat_map(live_lines));
    let model = or(
        &report.model_override,
        "automatic provider routing (no session override)",
    );
    let thread = or(&report.thread_id, "not started");
    lines.push(format!(
        "Agent:      {} · run {}",
        report.assistant_id, report.run_state
    ));
    lines.push(format!("Model:      {model}"));
    lines.push(format!(
        "Session:    {thread} · LangGraph {}",
        report.connection
    ));
    lines.push(format!("Budget:     {}", budget(report)));
    lines.extend(report.plugin_resolution.iter().map(plugin_line));
    let engagement = match report.engagement.as_str() {
        "" => String::new(),
        name => format!(" --engagement {name}"),
    };
    lines.push(String::new());
    lines.push("Host runtime details (middleware slot matrix, KG, Skillogy, MCP auth):".into());
    lines.push(format!("decepticon doctor --deep{engagement}"));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> DoctorReport {
        DoctorReport {
            version: "1.5.4".into(),
            assistant_id: "decepticon".into(),
            run_state: "idle".into(),
            connection: "connected".into(),
            ..DoctorReport::default()
        }
    }

    fn plugins(source: &str, value: Option<&str>, enabled: &[&str]) -> String {
        let enabled = enabled.iter().map(|name| (*name).into()).collect();
        let resolution = PluginResolution {
            source: source.into(),
            value: value.map(Into::into),
            enabled,
        };
        format_doctor_report(&DoctorReport {
            plugin_resolution: Some(resolution),
            ..base()
        })
    }

    fn assert_contains(report: &str, expected: &[&str]) {
        for text in expected {
            assert!(report.contains(text), "{text}\n{report}");
        }
    }

    #[test]
    fn shows_unscoped_default_and_not_confirmed_when_nothing_is_set() {
        assert_contains(
            &format_doctor_report(&base()),
            &[
                "Engagement: not selected",
                "target none (unscoped)",
                "authorization not confirmed",
                "execution default (no pin) · planning default (no pin)",
                "no budget_warning event yet this run",
                "decepticon doctor --deep",
            ],
        );
    }

    #[test]
    fn renders_scope_pins_and_budget_when_present() {
        let report = format_doctor_report(&DoctorReport {
            engagement: "acme".into(),
            target: "10.0.0.1".into(),
            target_type: "direct_scope".into(),
            authorization_confirmed: true,
            workflow_id: "redteam".into(),
            workflow_version: "3".into(),
            planning_workflow_id: "plan".into(),
            run_state: "running".into(),
            model_override: "anthropic/claude-opus-4-7".into(),
            thread_id: "t-123".into(),
            budget_usage: Some(BudgetUsage {
                spent: 0.35,
                cap: 0.5,
                pct: 70.0,
            }),
            ..base()
        });
        assert_contains(
            &report,
            &[
                "Engagement: acme",
                "target 10.0.0.1 (direct_scope) · authorization confirmed",
                "execution redteam@3 · planning plan@latest",
                "anthropic/claude-opus-4-7",
                "budget 70% (estimated spend 0.35 / 0.5 USD)",
                "--deep --engagement acme",
            ],
        );
    }

    #[test]
    fn renders_the_plugin_resolution() {
        assert!(!format_doctor_report(&base()).contains("Plugins:"));
        let vendor = plugins(
            "local_toml",
            Some("standard,vendor"),
            &["standard", "vendor"],
        );
        assert_contains(
            &vendor,
            &["Plugins:    standard, vendor · source local_toml (standard,vendor)"],
        );
        assert_contains(
            &plugins("env", Some("*"), &["*"]),
            &["all bundles (wildcard)"],
        );
        let empty = plugins("env", Some(","), &[]);
        assert_contains(&empty, &["none (empty allowlist)"]);
        assert!(!empty.contains("all bundles (wildcard)"));
        assert_contains(
            &plugins("default", None, &["standard"]),
            &["Plugins:    standard · source default\n"],
        );
    }
}
