//! A screen that records what commands ask of it.

use std::cell::RefCell;
use std::rc::Rc;

use decepticon_tui::commands::registry::{find_command, parse_slash_command};
use decepticon_tui::commands::types::{CommandContext, LocalCommand, Picker, TerminalCommand};
use decepticon_tui::hooks::agent::Commit;
use decepticon_tui::host::Host;
use futures::future::LocalBoxFuture;
use serde_json::{Value, json};

pub struct Screen {
    pub host: Rc<Host>,
    pub calls: Rc<RefCell<Vec<Value>>>,
    pub picker: RefCell<Option<Picker>>,
    /// Whether a picker can be shown.
    pub has_picker: bool,
    /// Whether conversation switches succeed.
    pub accepts: bool,
}

impl Screen {
    pub fn new(host: Rc<Host>) -> Self {
        Self {
            host,
            calls: Rc::default(),
            picker: RefCell::default(),
            has_picker: true,
            accepts: true,
        }
    }

    pub fn call(&self, call: Value) {
        self.calls.borrow_mut().push(call);
    }

    /// The text of every recorded call of one kind.
    pub fn texts(&self, kind: &str) -> Vec<String> {
        let calls = self.calls.borrow();
        let matching = calls.iter().filter(|call| call[0] == kind);
        matching
            .map(|call| call[1].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    pub fn events(&self) -> String {
        self.texts("event").join("\n")
    }

    pub fn last_event(&self) -> String {
        self.texts("event").pop().unwrap_or_default()
    }
}

/// Run a typed slash command to its end.
pub async fn run(screen: &Rc<Screen>, input: &str) {
    let parsed = parse_slash_command(input).expect("slash command");
    let command = find_command(&parsed.name).expect("known command");
    (command.execute)(parsed.args, screen.clone()).await;
}

fn local_name(command: LocalCommand) -> &'static str {
    match command {
        LocalCommand::BlueInbox => "blue-inbox",
        other => other.name(),
    }
}

impl CommandContext for Screen {
    fn host(&self) -> &Rc<Host> {
        &self.host
    }

    fn add_system_event(&self, content: &str) {
        self.call(json!(["event", content]));
    }

    fn clear_events(&self) {
        self.call(json!(["clear"]));
    }

    fn submit(&self, input: &str) {
        self.call(json!(["submit", input]));
    }

    fn exit(&self) {
        self.call(json!(["exit"]));
    }

    fn open_picker(&self, picker: Picker) -> bool {
        if !self.has_picker {
            return false;
        }
        let options: Vec<Value> = picker
            .options
            .iter()
            .map(|option| json!([option.label, option.value, option.description]))
            .collect();
        self.call(json!(["picker", picker.title, options]));
        *self.picker.borrow_mut() = Some(picker);
        true
    }

    fn run_local_command(
        &self,
        command: LocalCommand,
        args: String,
    ) -> LocalBoxFuture<'static, ()> {
        self.call(json!(["local", local_name(command), args]));
        Box::pin(std::future::ready(()))
    }

    fn select_assistant(&self, assistant: &str) -> LocalBoxFuture<'static, bool> {
        self.call(json!(["assistant", assistant]));
        Box::pin(std::future::ready(self.accepts))
    }

    /// Like the agent hook, reports a failed commit and refuses.
    fn mutate_workspace(&self, commit: Commit) -> LocalBoxFuture<'static, bool> {
        let (accepts, calls) = (self.accepts, self.calls.clone());
        Box::pin(async move {
            if !accepts {
                return false;
            }
            let result = commit().await;
            if let Err(error) = &result {
                calls.borrow_mut().push(json!(["event", error.message]));
            }
            result.is_ok()
        })
    }

    fn restore_session(&self, thread_id: &str) {
        self.call(json!(["restore", thread_id]));
    }

    fn terminal_command(&self, command: TerminalCommand, value: &str) {
        let name = match command {
            TerminalCommand::Tui => "tui",
            TerminalCommand::Mouse => "mouse",
        };
        self.call(json!(["terminal", name, value]));
    }
}
