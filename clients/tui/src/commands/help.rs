//! `/help`.

use super::registry;
use super::types::Command;
use crate::js;
use crate::utils::keyboard_help::KEYBOARD_HELP;

/// Display grouping. Commands not listed fall under "Other".
const CATEGORIES: [(&str, &[&str]); 7] = [
    (
        "Session",
        &["clear", "resume", "sessions", "queue", "export", "file"],
    ),
    ("Model & agents", &["model", "agent"]),
    ("Mode & scope", &["mode", "scope"]),
    ("Blue monitoring", &["blue", "alerts", "status"]),
    ("Diagnostics", &["doctor"]),
    ("Stack & plugins", &["plugins", "mcp"]),
    ("Meta", &["help", "quit"]),
];

const EXAMPLES: [(&str, &str); 5] = [
    ("/mode", "/mode red approve"),
    ("/scope", "/scope import <file> --confirm"),
    ("/resume", "/resume"),
    ("/export", "/export markdown ./findings.md"),
    ("/blue", "/blue up 127.0.0.1:3000"),
];

pub const HELP: Command = Command {
    name: "help",
    description: "Show available commands and shortcuts",
    aliases: &["?"],
    argument_hint: None,
    is_hidden: false,
    complete: None,
    execute: |_, context| {
        Box::pin(async move { context.add_system_event(&help_text(registry::commands())) })
    },
};

fn usage(command: &Command) -> String {
    match command.argument_hint {
        Some(hint) => format!("/{} {hint}", command.name),
        None => format!("/{}", command.name),
    }
}

fn describe(command: &Command, width: usize) -> String {
    let aliases: Vec<String> = command
        .aliases
        .iter()
        .map(|alias| format!("/{alias}"))
        .collect();
    let aliases = if aliases.is_empty() {
        String::new()
    } else {
        format!(" (also {})", aliases.join(", "))
    };
    format!(
        "  {}{}{aliases}",
        js::pad_end(&usage(command), width),
        command.description
    )
}

/// Commands by category, in the order in which each category first appears.
fn help_text(commands: &[Command]) -> String {
    let visible: Vec<&Command> = commands
        .iter()
        .filter(|command| !command.is_hidden)
        .collect();
    let name_width =
        |command: &&Command| js::len(command.name) + command.argument_hint.map_or(0, js::len) + 1;
    let width = visible.iter().map(name_width).max().unwrap_or_default() + 4;
    let mut groups: Vec<(&str, Vec<&Command>)> = Vec::new();
    let mut other = Vec::new();
    for command in visible {
        let Some((category, _)) = CATEGORIES
            .iter()
            .find(|(_, names)| names.contains(&command.name))
        else {
            other.push(command);
            continue;
        };
        match groups.iter_mut().find(|(name, _)| name == category) {
            Some((_, bucket)) => bucket.push(command),
            None => groups.push((category, vec![command])),
        }
    }
    if !other.is_empty() {
        groups.push(("Other", other));
    }
    let mut lines = vec!["Examples:".to_owned()];
    lines.extend(EXAMPLES.map(|(name, example)| format!("  {name:<10} {example}")));
    for (category, bucket) in groups {
        lines.push(String::new());
        lines.push(format!("Commands — {category}:"));
        lines.extend(bucket.into_iter().map(|command| describe(command, width)));
    }
    lines.push(String::new());
    lines.push("Shortcuts:".into());
    lines.extend(KEYBOARD_HELP[1..].iter().map(|line| (*line).to_owned()));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/golden/help.txt`: the original's `/help` text.
    #[test]
    fn matches_the_original() {
        assert_eq!(
            help_text(registry::commands()),
            include_str!("../../tests/golden/help.txt")
        );
    }
}
