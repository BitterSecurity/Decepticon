//! All slash commands: lookup, parsing and suggestions.

use std::sync::LazyLock;

use super::types::Command;
use super::{
    agent, blue, convenience, file, help, local, mode, model, plugins, scope, session, terminal,
};
use crate::js;

static COMMANDS: LazyLock<Vec<Command>> = LazyLock::new(|| {
    let mut commands = vec![
        help::HELP,
        session::CLEAR,
        file::FILE,
        session::QUIT,
        session::RESUME,
        model::MODEL,
        plugins::PLUGINS,
        mode::MODE,
        scope::SCOPE,
        agent::AGENT,
        blue::BLUE,
    ];
    commands.extend(local::COMMANDS);
    commands.extend(convenience::COMMANDS);
    commands.extend(terminal::COMMANDS);
    commands
});

pub fn commands() -> &'static [Command] {
    &COMMANDS
}

/// Find a command by name or alias.
pub fn find_command(input: &str) -> Option<&'static Command> {
    let name = input.to_lowercase();
    COMMANDS
        .iter()
        .find(|command| command.name == name || command.aliases.contains(&name.as_str()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: String,
    pub args: String,
}

/// `None` when the input is not a slash command.
pub fn parse_slash_command(input: &str) -> Option<SlashCommand> {
    let command = js::trim(input).strip_prefix('/')?;
    let (name, args) = command.split_once(' ').unwrap_or((command, ""));
    Some(SlashCommand {
        name: name.into(),
        args: js::trim(args).into(),
    })
}

/// The nearest command within two edits of a mistyped name.
pub fn suggest_command(input: &str) -> Option<&'static str> {
    let name = input.strip_prefix('/').unwrap_or(input).to_lowercase();
    if name.is_empty() || js::len(&name) > 32 {
        return None;
    }
    let candidates = COMMANDS.iter().flat_map(|command| {
        std::iter::once(&command.name)
            .chain(command.aliases)
            .map(|candidate| (distance(&name, candidate), command.name))
    });
    candidates
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

/// Levenshtein distance.
fn distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (index, ch) in left.chars().enumerate() {
        let mut carry = row[0];
        row[0] = index + 1;
        for (column, other) in right.iter().enumerate() {
            let substituted = carry + usize::from(ch != *other);
            carry = row[column + 1];
            row[column + 1] = (carry + 1).min(row[column] + 1).min(substituted);
        }
    }
    row[right.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_nearest_command_by_name_or_alias() {
        for (typed, expected) in [
            ("hlep", Some("help")),
            ("/modle", Some("mode")),
            ("exti", Some("quit")),
            ("statsu", Some("status")),
            ("zzzzzzz", None),
            ("", None),
            (&"a".repeat(33), None),
        ] {
            assert_eq!(suggest_command(typed), expected, "{typed}");
        }
    }

    #[test]
    fn parses_and_finds_commands() {
        let parsed = parse_slash_command("  /File  a b  ").expect("command");
        assert_eq!(
            (parsed.name.as_str(), parsed.args.as_str()),
            ("File", "a b")
        );
        assert_eq!(
            find_command(&parsed.name).map(|command| command.name),
            Some("file")
        );
        assert_eq!(parse_slash_command("text"), None);
        assert!(find_command("nope").is_none());
        for alias in [
            "new",
            "exit",
            "?",
            "about",
            "cwd",
            "continue",
            "r",
            "플러그인",
        ] {
            assert!(find_command(alias).is_some(), "{alias}");
        }
    }
}
