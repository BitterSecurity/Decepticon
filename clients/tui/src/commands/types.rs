//! What a slash command is and what it may use.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use crate::error::Result;
use crate::hooks::agent::Commit;
use crate::host::Host;

/// Runs after a picker selection; an error is shown in the conversation.
pub type Select = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerOption {
    pub label: String,
    pub value: String,
    pub description: Option<String>,
}

impl PickerOption {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            description: None,
        }
    }

    pub fn describe(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// A list the user chooses one entry from.
#[derive(Clone)]
pub struct Picker {
    pub title: String,
    pub options: Vec<PickerOption>,
    pub on_select: Select,
}

/// Commands that need the screen's own state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalCommand {
    Status,
    Doctor,
    Sessions,
    Export,
    Queue,
    Alerts,
    BlueInbox,
}

impl LocalCommand {
    /// The slash command the user typed.
    pub fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Doctor => "doctor",
            Self::Sessions => "sessions",
            Self::Export => "export",
            Self::Queue => "queue",
            Self::Alerts => "alerts",
            Self::BlueInbox => "blue",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalCommand {
    Tui,
    Mouse,
}

/// What the screen offers to commands.
pub trait CommandContext {
    fn host(&self) -> &Rc<Host>;
    fn add_system_event(&self, content: &str);
    fn clear_events(&self);
    fn submit(&self, input: &str);
    fn exit(&self);
    /// False when no picker can be shown; the command then prints a listing.
    fn open_picker(&self, picker: Picker) -> bool;
    fn run_local_command(&self, command: LocalCommand, args: String)
    -> LocalBoxFuture<'static, ()>;
    /// Switch conversations; false when the switch was refused and reported.
    fn select_assistant(&self, assistant: &str) -> LocalBoxFuture<'static, bool>;
    /// Change workspace files while nothing runs.
    fn mutate_workspace(&self, commit: Commit) -> LocalBoxFuture<'static, bool>;
    fn restore_session(&self, thread_id: &str);
    fn terminal_command(&self, command: TerminalCommand, value: &str);
}

pub type Context = Rc<dyn CommandContext>;
pub type Execution = LocalBoxFuture<'static, ()>;

#[derive(Clone, Debug)]
pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    pub aliases: &'static [&'static str],
    pub argument_hint: Option<&'static str>,
    pub is_hidden: bool,
    /// Suggestions for the whole argument text.
    pub complete: Option<fn(&Host, &str) -> Vec<String>>,
    pub execute: fn(String, Context) -> Execution,
}

/// The entries of `choices` that extend the typed text.
pub fn matching(choices: &[&str], typed: &str) -> Vec<String> {
    choices
        .iter()
        .filter(|choice| choice.starts_with(typed))
        .map(|choice| (*choice).into())
        .collect()
}

/// `matching` for the first argument only.
pub fn first_token(choices: &[&str], typed: &str) -> Vec<String> {
    if typed.contains(' ') {
        Vec::new()
    } else {
        matching(choices, typed)
    }
}
