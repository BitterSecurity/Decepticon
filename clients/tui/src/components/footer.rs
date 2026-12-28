//! The status lines below the prompt.

use super::{dim, plain, tinted};
use crate::hooks::agent::{BudgetUsage, RunState};
use crate::js;
use crate::ui::{Border, BoxNode, Slot, Text, column, row};
use crate::utils::agents::label_for_agent;
use crate::utils::run_controls::RuntimeStatus;
use crate::utils::theme::{BORDER, FOCUS, MUTED, RAISED, SURFACE};

/// What the footer shows.
#[derive(Clone, Debug, Default)]
pub struct FooterView<'a> {
    pub assistant: &'a str,
    pub active_agent: Option<&'a str>,
    pub engagement: &'a str,
    pub model: &'a str,
    pub run_state: RunState,
    pub runtime: Option<&'a RuntimeStatus>,
    pub budget: Option<BudgetUsage>,
}

/// The clickable entries of the first line and the commands they run.
#[derive(Debug, Default)]
pub struct SessionFooter {
    slots: [Slot; 4],
}

const COMMANDS: [&str; 4] = ["/mode", "/mode", "/resume", "/model"];

fn action(label: &str, value: Text) -> BoxNode {
    let label = tinted(format!("{label} "), MUTED);
    row().margin_right(2).child(plain(label).span(value))
}

/// Integers with commas, up to three decimals.
fn grouped(value: f64) -> String {
    let text = js::number((value * 1000.0).round() / 1000.0);
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, format!(".{fraction}")),
        None => (text.as_str(), String::new()),
    };
    let digits = whole.trim_start_matches('-');
    let mut out = whole[..whole.len() - digits.len()].to_owned();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out + &fraction
}

fn autocompact(status: &RuntimeStatus) -> String {
    status.autocompact.map_or_else(|| "auto".into(), js::number)
}

fn context(status: &RuntimeStatus) -> String {
    let Some(tokens) = status.context_tokens else {
        return "not reported".into();
    };
    match status.context_window.filter(|window| *window != 0.0) {
        Some(window) => {
            // `Math.round` rounds halves up.
            let percent = (tokens / window * 100.0 + 0.5).floor();
            let (tokens, window) = (grouped(tokens), grouped(window));
            format!("{tokens}/{window} ({}%)", js::number(percent))
        }
        None => {
            let about = if status.estimated { "≈" } else { "" };
            format!("{about}{}", grouped(tokens))
        }
    }
}

fn runtime_row(status: &RuntimeStatus) -> BoxNode {
    let served = status
        .served_model
        .as_deref()
        .filter(|model| !model.is_empty());
    let label = if served.is_some() { "Served" } else { "Route" };
    let compact = format!("{} · {}", autocompact(status), status.compaction.as_str());
    let fallback = (status.fallback_attempt > 0.0)
        .then(|| action("Fallback", plain(js::number(status.fallback_attempt))));
    row()
        .wrap()
        .child(action(label, plain(served.unwrap_or(&status.route))))
        .child(action(
            "Effort",
            plain(format!("{} (requested)", status.effort)),
        ))
        .child(action("Context", plain(context(status))))
        .child(action("Compact", plain(compact)))
        .children(fallback)
}

fn mode(assistant: &str) -> &'static str {
    match assistant {
        "decepticon_intake" => "INTAKE",
        "soundwave" => "PLAN",
        "autobot" => "BLUE",
        _ => "RED",
    }
}

fn hint(state: RunState) -> &'static str {
    match state {
        state if state.is_active() => {
            "Esc / Ctrl+C pause · Ctrl+C twice cancel · /queue edit · ? shortcuts"
        }
        RunState::Paused => {
            "Enter send a follow-up to continue · /resume sessions · Ctrl+C cancel · ? shortcuts"
        }
        _ => "Enter send · Shift+Enter newline · /resume sessions · ? shortcuts",
    }
}

impl SessionFooter {
    pub fn node(&self, view: &FooterView<'_>) -> BoxNode {
        let assistant = view.assistant;
        let served = view
            .runtime
            .and_then(|status| status.served_model.as_deref());
        let or = |text: &str, default: &str| -> String {
            if text.is_empty() { default } else { text }.into()
        };
        let badge = tinted(format!(" {} ", mode(assistant)), FOCUS)
            .bold()
            .background(RAISED);
        let model = or(view.model, &or(served.unwrap_or_default(), "automatic"));
        let agent = label_for_agent(view.active_agent.unwrap_or(assistant));
        let entries = [
            action("Mode", badge),
            action("Agent", plain(agent)),
            action("Session", plain(or(view.engagement, "default"))),
            action("Model", plain(model)),
        ];
        let entries = entries
            .into_iter()
            .zip(&self.slots)
            .map(|(entry, slot)| entry.slot(slot));
        let budget = view.budget.map(|usage| {
            plain("Budget ")
                .span(plain(format!("{}%", js::number(usage.pct))).bold())
                .span(format!(
                    " · ${} / ${}",
                    js::number(usage.spent),
                    js::number(usage.cap)
                ))
        });
        column()
            .background(SURFACE)
            .border(Border::Top, BORDER)
            .padding_x(1)
            .child(row().wrap().column_gap(1).children(entries))
            .children(view.runtime.map(runtime_row))
            .children(budget)
            .child(tinted(hint(view.run_state), MUTED).truncate())
    }

    /// The command behind the entry at a screen position.
    pub fn command_at(&self, x: i32, y: i32) -> Option<&'static str> {
        let hit = |slot: &Slot| slot.get().is_some_and(|rect| rect.contains(x, y));
        let index = self.slots.iter().position(hit)?;
        Some(COMMANDS[index])
    }
}

/// `budget 70% (estimated spend 0.35 / 0.5 USD)`.
pub fn budget_line(usage: BudgetUsage) -> Text {
    let BudgetUsage { spent, cap, pct } = usage;
    let [spent, cap, pct] = [spent, cap, pct].map(js::number);
    dim(format!(
        "budget {pct}% (estimated spend {spent} / {cap} USD)"
    ))
}

/// The model route and context use in one line.
pub fn runtime_line(status: &RuntimeStatus) -> Text {
    let agent = match status.agent.as_str() {
        "" => String::new(),
        agent => format!("{agent} · "),
    };
    let served = status
        .served_model
        .as_deref()
        .filter(|model| !model.is_empty());
    let model = served.unwrap_or(&status.route);
    let mut line = format!(
        "{agent}model {model} · effort {} (requested)",
        status.effort
    );
    if status.fallback_attempt != 0.0 {
        line += &format!(" · fallback {}", js::number(status.fallback_attempt));
    }
    if let Some(tokens) = status.context_tokens {
        let about = if status.estimated { "≈" } else { "" };
        line += &format!(" · context {about}{}", js::number(tokens));
    }
    let compaction = status.compaction.as_str();
    line += &format!(" · compact {} · {compaction}", autocompact(status));
    dim(line).truncate()
}
