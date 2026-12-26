//! The slash command menu.

use crate::commands::types::Command;
use crate::host::Host;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub value: String,
    pub description: String,
    /// Argument hint shown after the description.
    pub hint: Option<&'static str>,
}

/// What Tab inserts: a command is followed by a space.
impl Completion {
    pub fn accepted(&self) -> String {
        let space = if self.value.contains(' ') { "" } else { " " };
        format!("{}{space}", self.value)
    }
}

pub fn completions(host: &Host, text: &str, commands: &[Command]) -> Vec<Completion> {
    if !text.starts_with('/') || text.contains('\n') {
        return Vec::new();
    }
    if let Some((typed, argument)) = text.split_once(' ') {
        return arguments(host, typed, argument, commands);
    }
    let visible = commands.iter().filter(|command| !command.is_hidden);
    let mut choices: Vec<Completion> = visible
        .flat_map(|command| {
            let names = std::iter::once(&command.name).chain(command.aliases);
            names.map(|name| Completion {
                value: format!("/{name}"),
                description: if *name == command.name {
                    command.description.into()
                } else {
                    format!("{} (/{})", command.description, command.name)
                },
                hint: command.argument_hint,
            })
        })
        .filter(|choice| choice.value.starts_with(text))
        .collect();
    choices.sort_by_key(|choice| choice.value != text);
    choices
}

fn arguments(host: &Host, typed: &str, argument: &str, commands: &[Command]) -> Vec<Completion> {
    let name = typed[1..].to_lowercase();
    let found = commands
        .iter()
        .find(|command| command.name == name || command.aliases.contains(&name.as_str()));
    let Some(command) = found else {
        return Vec::new();
    };
    let values = command.complete.map(|complete| complete(host, argument));
    let choice = |value: String| Completion {
        value: format!("{typed} {value}"),
        description: command.description.into(),
        hint: command.argument_hint,
    };
    values.into_iter().flatten().map(choice).collect()
}

/// What Enter sends. A literal match wins over a command sharing its prefix.
pub fn completed_input(text: &str, choices: &[Completion], selected: usize) -> String {
    if text.ends_with(' ') || choices.iter().any(|choice| choice.value == text) {
        return text.into();
    }
    choices
        .get(selected)
        .map_or_else(|| text.into(), |choice| choice.value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::types::{Context, Execution, matching};
    use crate::env::Env;

    fn nothing(_: String, _: Context) -> Execution {
        Box::pin(std::future::ready(()))
    }

    fn modes(_: &Host, typed: &str) -> Vec<String> {
        matching(&["plan", "red", "blue"], typed)
    }

    /// `model` before `mode`, as in the real registry.
    fn complete(text: &str) -> Vec<Completion> {
        let model = Command {
            name: "model",
            description: "Model",
            aliases: &[],
            argument_hint: None,
            is_hidden: false,
            complete: None,
            execute: nothing,
        };
        let mode = Command {
            name: "mode",
            description: "Mode",
            complete: Some(modes),
            ..model.clone()
        };
        let host = Host::new(Env::default()).expect("host");
        completions(&host, text, &[model, mode])
    }

    #[test]
    fn preserves_exact_commands_when_a_sibling_shares_the_prefix() {
        for text in ["/mode", "/model"] {
            assert_eq!(completed_input(text, &complete(text), 0), text);
        }
        assert_eq!(complete("/mode")[0].value, "/mode");
    }

    #[test]
    fn submits_the_highlighted_command_when_the_input_is_partial() {
        assert_eq!(completed_input("/m", &complete("/m"), 1), "/mode");
    }

    #[test]
    fn completes_an_argument() {
        assert_eq!(
            completed_input("/mode b", &complete("/mode b"), 0),
            "/mode blue"
        );
    }

    #[test]
    fn opens_a_command_without_choosing_an_argument_after_tab() {
        assert_eq!(completed_input("/mode ", &complete("/mode "), 0), "/mode ");
    }
}
