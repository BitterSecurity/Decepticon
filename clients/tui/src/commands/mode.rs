//! `/mode`: switch between the Intake, Plan, Red and Blue conversations.

use super::blue::launch::{blue_config_path, blue_up, engagement_label};
use super::blue::service::blue_monitor_ready;
use super::types::{Command, CommandContext, Context, Picker, PickerOption, matching};
use crate::error::Result;
use crate::host::Host;
use crate::js;

const MODES: [(&str, &str); 4] = [
    ("intake", "decepticon_intake"),
    ("plan", "soundwave"),
    ("red", "decepticon"),
    ("blue", "autobot"),
];

pub const MODE: Command = Command {
    name: "mode",
    description: "Switch Intake, Plan, Red, or Blue conversation",
    aliases: &[],
    argument_hint: Some("[intake | plan | red | blue]"),
    is_hidden: false,
    complete: Some(|_, args| matching(&MODES.map(|(name, _)| name), args)),
    execute: |args, context| Box::pin(async move { run(js::trim(&args), context).await }),
};

fn current_mode(host: &Host) -> &'static str {
    let selected = host.assistant_override();
    let assistant = if selected.is_empty() {
        host.env.text("DECEPTICON_ASSISTANT_ID")
    } else {
        selected
    };
    MODES
        .iter()
        .find(|(_, graph)| *graph == assistant)
        .map_or("red", |(name, _)| name)
}

async fn run(args: &str, context: Context) {
    let selected = args.to_lowercase();
    if selected.is_empty() {
        choose(&context);
        return;
    }
    let Some((mode, assistant)) = MODES.iter().find(|(name, _)| *name == selected) else {
        context.add_system_event("Usage: /mode intake | plan | red | blue");
        return;
    };
    if let Err(error) = enter(mode, assistant, args, &context).await {
        let label = match *mode {
            "blue" => "Blue",
            "intake" => "Intake",
            _ => "Mode",
        };
        let current = current_mode(context.host());
        context.add_system_event(&format!(
            "{label} unavailable: {} — staying in {current} mode.",
            error.message
        ));
    }
}

fn choose(context: &Context) {
    let current = current_mode(context.host());
    let selection = context.clone();
    let picker = Picker {
        title: format!("Mode (current: {current})"),
        options: [
            (
                "Intake",
                "intake",
                "Draft scope with Decepticon; no approval or execution",
            ),
            ("Plan", "plan", "Draft scope with Soundwave"),
            ("Red", "red", "Decepticon; enforces the engagement scope"),
            (
                "Blue",
                "blue",
                "Blue Cell; connect a local sensor for telemetry",
            ),
        ]
        .map(|(label, value, description)| PickerOption::new(label, value).describe(description))
        .to_vec(),
        on_select: std::rc::Rc::new(move |value| {
            let context = selection.clone();
            Box::pin(async move {
                run(&value, context).await;
                Ok(())
            })
        }),
    };
    if !context.open_picker(picker) {
        context.add_system_event(&format!("Current mode: {current}. Use /mode intake, /mode plan, /mode red, or /mode blue. Intake drafts do not approve RoE or start execution; Blue requires a connected local sensor."));
    }
}

/// Blue needs a running sensor, so entering it starts the stack from the
/// engagement configuration. False when there is nothing to start from.
///
/// As in the original, the word is matched case-sensitively here, so `/mode BLUE`
/// treats `BLUE` as a target address and is refused.
async fn prepare_blue(typed: &str, context: &dyn CommandContext) -> Result<bool> {
    let host = context.host();
    if blue_monitor_ready(host).await {
        return Ok(true);
    }
    if typed != "blue" {
        blue_up(&format!("up {typed}"), context).await?;
        return Ok(true);
    }
    let label = engagement_label(host);
    if label.is_empty() || !blue_config_path(host)?.exists() {
        context.add_system_event("Blue requires a running AutoBot sensor. Start one with /mode blue 127.0.0.1:3000, or configure the engagement first: /blue engagement create --label <label> --target 127.0.0.1:3000");
        return Ok(false);
    }
    blue_up("up", context).await?;
    Ok(true)
}

async fn enter(mode: &str, assistant: &str, typed: &str, context: &Context) -> Result<()> {
    if mode == "blue" && !prepare_blue(typed, &**context).await? {
        return Ok(());
    }
    if !context.select_assistant(assistant).await {
        return Ok(());
    }
    context.host().set_assistant_override(assistant);
    let notice = match mode {
        "intake" => Some(
            "Intake collects a draft scope. A trusted operator action must approve RoE before execution.",
        ),
        "red" => Some(
            "Red enforces the engagement scope in plan/roe.json. Create the engagement with targets, or import a scope with /scope import <file> --confirm.",
        ),
        "blue" => Some(
            "Blue conversation selected — the AutoBot sensor stack is running. Send target traffic to http://127.0.0.1:18080; use /blue status to inspect coverage.",
        ),
        _ => None,
    };
    if let Some(notice) = notice {
        context.add_system_event(notice);
    }
    context.add_system_event(&format!(
        "Mode: {mode}. The next message goes to {assistant}."
    ));
    Ok(())
}
