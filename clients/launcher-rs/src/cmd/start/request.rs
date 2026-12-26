//! What was asked for, checked before the start changes anything.

use super::Mode;
use crate::cmd::desktop_runtime::{DesktopModelRuntime, parse_desktop_runtime};
use crate::cmd::desktop_terminal::{DesktopTerminalOwner, desktop_terminal_request};
use crate::cmd::runtime_controls::runtime_controls_environment;
use crate::cmd::workflow::workflow_environment;
use crate::cobra::Invocation;
use crate::internal::config::Env;
use crate::internal::platform::go::{Error, Result};

/// The value of `--resume` without a thread.
const PICKER: &str = "picker";

pub struct Request<'a> {
    pub mode: Mode<'a>,
    /// The model that the desktop app selected.
    pub desktop: Option<DesktopModelRuntime>,
    pub terminal: Option<DesktopTerminalOwner>,
    pub skip_update: bool,
    pub model: &'a str,
    pub thread: &'a str,
    pub latest: bool,
    no_alt_screen: bool,
    no_mouse: bool,
    workflow: Env,
    controls: Env,
}

impl<'a> Request<'a> {
    pub fn read(call: &'a Invocation<'_>, args: &'a [String], mode: &Mode<'a>) -> Result<Self> {
        let desktop = parse_desktop_runtime(mode.is_existing())?;
        let terminal = desktop_terminal_request()?;
        if terminal.is_some() && !(mode.is_service() && desktop.is_some()) {
            return Err(Error::new(
                "owned terminal registration requires Desktop service startup",
            ));
        }
        Ok(Self {
            mode: *mode,
            desktop,
            terminal,
            workflow: workflow_environment(call)?,
            controls: runtime_controls_environment(call)?,
            thread: selected_thread(call.string("resume"), args)?,
            latest: call.bool("continue"),
            // The desktop app has updates of its own.
            skip_update: call.bool("no-update") || mode.is_existing(),
            model: call.string("model"),
            no_alt_screen: call.bool("no-alt-screen"),
            no_mouse: call.bool("no-mouse"),
        })
    }

    /// The settings of this session for the conversation, on top of those for
    /// every session.
    pub fn apply_to(&self, session: &mut Env) {
        let mut set = |name: &str, value: &str| {
            session.insert(name.to_owned(), value.to_owned());
        };
        if self.no_alt_screen {
            set("DECEPTICON_TUI", "inline");
        }
        if self.no_mouse {
            set("DECEPTICON_MOUSE", "0");
        }
        for (name, value) in self.workflow.iter().chain(&self.controls) {
            set(name, value);
        }
        if !self.model.is_empty() {
            set("DECEPTICON_MODEL_OVERRIDE", self.model);
        }
        match self.thread {
            _ if self.latest => set("DECEPTICON_RESUME_LATEST", "true"),
            "" => {}
            PICKER => set("DECEPTICON_RESUME_PICKER", "true"),
            thread => set("DECEPTICON_THREAD_ID", thread),
        }
    }

    /// When the conversation has no thread yet.
    pub fn thread_hint(&self) -> &str {
        match self.thread {
            "" | PICKER => "created on first attach",
            thread => thread,
        }
    }
}

/// `--resume THREAD` leaves the thread as an argument, because the flag takes a
/// value only after `=`.
fn selected_thread<'a>(resume: &'a str, args: &'a [String]) -> Result<&'a str> {
    match args {
        [] => Ok(resume),
        [thread] if resume == PICKER => Ok(thread),
        _ => Err(Error::new(
            "unexpected arguments; use --resume=THREAD_ID or --continue",
        )),
    }
}
