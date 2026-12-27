//! Ported component tests of the Ink client.

use decepticon_tui::components::footer::{FooterView, SessionFooter, budget_line, runtime_line};
use decepticon_tui::components::messages::error::error_message;
use decepticon_tui::components::transcript::{Pager, transcript_lines};
use decepticon_tui::components::{Look, event_item::event_lines};
use decepticon_tui::hooks::agent::{BudgetUsage, RunState};
use decepticon_tui::terminal::Key;
use decepticon_tui::types::{AgentEvent, EventKind};
use decepticon_tui::ui::width::width;
use decepticon_tui::ui::{Level, Node, draw};
use decepticon_tui::utils::run_controls::runtime_event;
use serde_json::json;

use crate::records::runtime;

fn frame(node: impl Into<Node>) -> String {
    draw(node, 100, Level::None).lines().join("\n")
}

#[track_caller]
fn has(frame: &str, parts: &[&str]) {
    for part in parts {
        assert!(frame.contains(part), "{part:?} is missing in\n{frame}");
    }
}

#[test]
fn an_error_shows_tool_cause_recovery_and_dismiss_hint() {
    let content = json!({
        "is_error": true,
        "tool": "Bash",
        "cause": "sandbox HTTP daemon not responding",
        "recovery": "Run decepticon doctor --deep to diagnose",
    });
    let look = Look::default();
    let shown = frame(error_message(&content.to_string(), true, &look));
    let cause = "sandbox HTTP daemon not responding";
    let recovery = "Recovery: Run decepticon doctor --deep";
    has(&shown, &["[Bash]", cause, recovery, "\n  esc to dismiss"]);

    let plain = frame(error_message(
        "Some plain error from the agent.",
        false,
        &look,
    ));
    has(&plain, &["error>", "Some plain error from the agent."]);
    assert!(!plain.contains("Recovery:") && !plain.contains("dismiss"));

    let long = frame(error_message(&"e".repeat(1001), true, &look));
    has(
        &long,
        &["\nctrl+o to expand · esc to dismiss\n (ctrl+o to expand)"],
    );
    let short = frame(error_message("e", true, &look));
    assert_eq!(short, "\nerror> e\nesc to dismiss");
}

#[test]
fn a_structured_tool_error_replaces_the_raw_result() {
    let event = |content: String| AgentEvent {
        tool_name: Some("ops_start".into()),
        tool_args: json!({ "workload": "ad" }).as_object().cloned(),
        ..AgentEvent::new(EventKind::ToolResult, content)
    };
    let envelope = json!({
        "is_error": true,
        "tool": "ops_start",
        "cause": "opscontrol_unreachable: missing socket",
        "recovery": "bring it up via `decepticon start`",
    });
    let lines = |content| event_lines(&event(content), &Look::default(), 100, Level::None);
    let shown = lines(envelope.to_string()).join("\n");
    let cause = "opscontrol_unreachable";
    has(&shown, &["error>", "[ops_start]", cause, "Recovery:"]);
    let shown = lines(r#"{"state":"running"}"#.into()).join("\n");
    has(&shown, &[r#"{"state":"running"}"#]);
    assert!(!shown.contains("Recovery:"));
}

#[test]
fn the_runtime_line_does_not_claim_a_failed_compaction_worked() {
    let status =
        json!({ "model": "primary", "effort": "low", "autocompact": 4096, "context_tokens": 120 });
    let status = runtime_event(None, "runtime_status", &status);
    let fallback = json!({ "model": "fallback", "attempt": 1 });
    let status = runtime_event(status, "model_fallback_engaged", &fallback);
    let status = runtime_event(status, "summarization_skipped", &json!({})).expect("status");
    has(
        &frame(runtime_line(&status)),
        &[
            "model fallback",
            "effort low (requested)",
            "fallback 1",
            "context ≈120",
            "compact 4096 · skipped",
        ],
    );
}

#[test]
fn the_budget_line_shows_the_estimate() {
    let usage = BudgetUsage {
        spent: 0.35,
        cap: 0.5,
        pct: 70.0,
    };
    let expected = "budget 70% (estimated spend 0.35 / 0.5 USD)";
    assert_eq!(frame(budget_line(usage)), expected);
}

#[test]
fn the_session_footer_separates_selection_route_and_context() {
    let status = runtime(&json!({
        "agent": "decepticon", "route": "auth/gpt-6-astra", "effort": "provider default",
        "contextTokens": 4091, "estimated": true, "autocompact": "auto",
        "compaction": "checked", "fallbackAttempt": 0,
    }));
    let view = FooterView {
        assistant: "decepticon",
        engagement: "fixture",
        model: "auth/gpt-5.6-sol",
        run_state: RunState::Paused,
        runtime: Some(&status),
        ..FooterView::default()
    };
    has(
        &frame(SessionFooter::default().node(&view)),
        &[
            "RED",
            "auth/gpt-5.6-sol",
            "Route auth/gpt-6-astra",
            "Effort provider default (requested)",
            "Context ≈4,091",
            "Compact auto · checked",
            "follow-up to continue",
            "/resume sessions",
        ],
    );
}

#[test]
fn the_session_footer_reports_skipped_compaction_and_intake() {
    let status = runtime(&json!({
        "route": "smoke/model", "contextTokens": 1200, "estimated": true,
        "autocompact": 1024, "compaction": "skipped",
    }));
    let mut view = FooterView {
        assistant: "decepticon",
        runtime: Some(&status),
        ..FooterView::default()
    };
    let shown = frame(SessionFooter::default().node(&view));
    has(&shown, &["Compact 1024 · skipped"]);
    view.assistant = "decepticon_intake";
    view.runtime = None;
    let shown = frame(SessionFooter::default().node(&view));
    has(&shown, &["Mode  INTAKE "]);
    assert!(!shown.contains("Mode  RED "));
}

#[test]
fn footer_entries_know_their_commands() {
    let footer = SessionFooter::default();
    assert_eq!(footer.command_at(1, 1), None);
    let view = FooterView {
        assistant: "decepticon",
        ..FooterView::default()
    };
    let shown = frame(footer.node(&view));
    let line = shown.lines().nth(1).expect("entries");
    let at = |label: &str| width(line.split(label).next().expect("label")) as i32;
    for (label, command) in [
        ("Mode", "/mode"),
        ("Agent", "/mode"),
        ("Session", "/resume"),
        ("Model", "/model"),
    ] {
        assert_eq!(footer.command_at(at(label), 1), Some(command));
    }
    assert_eq!(footer.command_at(at("Agent"), 2), None);
}

#[test]
fn transcript_text_wraps_without_controls_or_lost_graphemes() {
    let content = "한글🙂abc".repeat(8);
    let event = AgentEvent::new(
        EventKind::ToolResult,
        format!("\u{1b}[31m{content}\u{1b}[0m"),
    );
    let lines = transcript_lines(&[event], 12);
    assert!(lines.iter().all(|line| width(line) <= 12));
    assert_eq!(lines[2..lines.len() - 1].concat(), content);
    assert!(!lines.concat().contains('\u{1b}'));
}

#[test]
fn a_historical_page_stays_put_while_events_arrive() {
    let event = |content: String| AgentEvent::new(EventKind::System, content);
    let mut events: Vec<AgentEvent> = (0..40).map(|i| event(format!("line-{i}"))).collect();
    let mut pager = Pager::default();
    let show = |pager: &Pager, events: &[AgentEvent]| {
        frame(pager.node(&transcript_lines(events, 100), 24))
    };
    let page = |pager: &mut Pager, events: &[AgentEvent], down: bool| {
        let key = Key {
            page_up: !down,
            page_down: down,
            ..Key::default()
        };
        pager.key(&key, transcript_lines(events, 100).len(), 24);
    };
    has(&show(&pager, &events), &["line-39"]);
    page(&mut pager, &events, false);
    let before = show(&pager, &events);
    assert!(!before.contains("line-39"));
    events.push(event("newest".into()));
    let body = |frame: &str| frame.split_once('\n').map(|(_, body)| body.to_owned());
    assert_eq!(body(&show(&pager, &events)), body(&before));
    page(&mut pager, &events, true);
    has(&show(&pager, &events), &["line-39"]);
    page(&mut pager, &events, true);
    has(&show(&pager, &events), &["newest"]);
}
