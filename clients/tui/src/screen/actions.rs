//! What the user can do from anywhere on the screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::future::LocalBoxFuture;

use crate::commands::registry::{find_command, parse_slash_command, suggest_command};
use crate::commands::types::{CommandContext, LocalCommand, Picker, TerminalCommand};
use crate::hooks::agent::{Agent, Commit};
use crate::hooks::local_commands::LocalCommands;
use crate::host::Host;
use crate::js;
use crate::terminal::modes::Modes;

/// Shared by the screen and the commands it runs.
pub struct Actions {
    pub host: Rc<Host>,
    pub agent: Rc<Agent>,
    pub local: Rc<LocalCommands>,
    pub modes: Cell<Modes>,
    /// Control sequences to write before the next frame.
    pub writes: Rc<RefCell<String>>,
    /// The user asked to leave.
    pub exit: Cell<bool>,
    /// The prompt is shown instead of the pending question.
    pub question_hidden: Cell<bool>,
}

impl Actions {
    /// Send a message or run a slash command.
    pub fn submit_line(self: &Rc<Self>, input: &str) {
        let input = js::trim(input);
        if input.is_empty() {
            return;
        }
        if let Some(command) = parse_slash_command(input) {
            return self.run_command(&command.name, command.args);
        }
        let active = self.agent.view().run_state.is_active();
        if active {
            self.agent.enqueue(input);
        } else {
            self.agent.submit(input);
        }
    }

    fn run_command(self: &Rc<Self>, name: &str, args: String) {
        if name == "answer" && self.agent.view().active_question.is_some() {
            self.question_hidden.set(false);
            self.host.redraw.notify_one();
            return;
        }
        if let Some(command) = find_command(name) {
            // Commands run even while the agent works.
            let context: Rc<dyn CommandContext> = self.clone();
            tokio::task::spawn_local((command.execute)(args, context));
            return;
        }
        let hint = suggest_command(name)
            .map(|name| format!(" Did you mean /{name}?"))
            .unwrap_or_default();
        self.agent.add_system_event(&format!(
            "Unknown command: /{name}.{hint} Type /help for available commands."
        ));
    }

    /// Close the picker and run what it was opened for.
    pub fn choose(&self, picker: &Rc<Picker>, value: String) {
        self.local.set_picker(None);
        let chosen = (picker.on_select)(value);
        let agent = self.agent.clone();
        tokio::task::spawn_local(async move {
            if let Err(error) = chosen.await {
                agent.add_system_event(&error.message);
            }
        });
    }

    fn change_modes(&self, change: impl FnOnce(&mut Modes)) {
        let mut modes = self.modes.get();
        change(&mut modes);
        self.modes.set(modes);
        self.host.redraw.notify_one();
    }
}

impl CommandContext for Actions {
    fn host(&self) -> &Rc<Host> {
        &self.host
    }

    fn add_system_event(&self, content: &str) {
        self.agent.add_system_event(content);
    }

    fn clear_events(&self) {
        self.agent.clear_events();
    }

    fn submit(&self, input: &str) {
        self.agent.submit(input);
    }

    fn exit(&self) {
        self.exit.set(true);
        self.host.redraw.notify_one();
    }

    fn open_picker(&self, picker: Picker) -> bool {
        self.local.set_picker(Some(picker));
        true
    }

    fn run_local_command(
        &self,
        command: LocalCommand,
        args: String,
    ) -> LocalBoxFuture<'static, ()> {
        let local = self.local.clone();
        Box::pin(async move { local.run(command, &args).await })
    }

    fn select_assistant(&self, assistant: &str) -> LocalBoxFuture<'static, bool> {
        let (agent, assistant) = (self.agent.clone(), assistant.to_owned());
        Box::pin(async move { agent.select_assistant(&assistant, None).await })
    }

    fn mutate_workspace(&self, commit: Commit) -> LocalBoxFuture<'static, bool> {
        let agent = self.agent.clone();
        Box::pin(async move { agent.mutate_workspace(commit).await })
    }

    fn restore_session(&self, thread_id: &str) {
        self.agent.resume(Some(thread_id), true);
    }

    fn terminal_command(&self, command: TerminalCommand, value: &str) {
        let modes = self.modes.get();
        match (command, value) {
            (TerminalCommand::Tui, "inline" | "fullscreen") => {
                self.change_modes(|modes| modes.set_fullscreen(value == "fullscreen"));
            }
            (TerminalCommand::Tui, _) => self.agent.add_system_event(&format!(
                "Terminal: {}. Usage: /tui inline | fullscreen",
                modes.name()
            )),
            (TerminalCommand::Mouse, "on" | "off") => {
                self.change_modes(|modes| modes.mouse = value == "on");
            }
            (TerminalCommand::Mouse, _) => self.agent.add_system_event(&format!(
                "Mouse: {}. Usage: /mouse on | off. Shift+drag uses native terminal selection.",
                if modes.mouse { "on" } else { "off" }
            )),
        }
    }
}
