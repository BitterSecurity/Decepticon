//! The main screen: the conversation, the prompt and what replaces them.

mod actions;
mod history;
mod input;
mod view;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use actions::Actions;
pub use input::Request;
pub use view::Shown;

use crate::commands::types::Picker;
use crate::components::activity::Activity;
use crate::components::footer::SessionFooter;
use crate::components::transcript::Pager;
use crate::composer::Composer;
use crate::hooks::agent::Agent;
use crate::hooks::blue_notifications::{BlueNotifications, fetch_page};
use crate::hooks::global_keys::GlobalKeys;
use crate::hooks::local_commands::LocalCommands;
use crate::hooks::service_status::{self, ServiceStatus};
use crate::hooks::spinner::Spinner;
use crate::host::Host;
use crate::pickers::{CommandPicker, QuestionPicker};
use crate::terminal::modes::Modes;
use crate::terminal::tty::TerminalSize;
use crate::types::ScreenMode;
use crate::ui::Level;
use crate::utils::markdown;
use crate::utils::thread_store::ThreadScope;
use crate::viewport::Viewport;
use history::History;

/// Which layout is shown. The prompt is opened anew in each of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Restoring,
    Fullscreen,
    Inline,
    InlineTranscript,
}

/// Bracketed paste after a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paste {
    pub on: bool,
    pub sequence: &'static str,
}

/// How colors and links are written.
#[derive(Clone, Copy, Debug, Default)]
pub struct Appearance {
    pub level: Level,
    pub markdown: markdown::Options,
}

pub struct Screen {
    pub actions: Rc<Actions>,
    pub size: TerminalSize,
    appearance: Appearance,
    blue: Rc<BlueNotifications>,
    /// Counts opened sessions; the inline view prints each from the start.
    opened: Rc<Cell<u64>>,
    mode: ScreenMode,
    composer: Option<(View, String, Composer)>,
    picker: Option<CommandPicker>,
    question: Option<QuestionPicker>,
    /// Assistant and question the hidden question belongs to.
    asked: (String, Option<String>),
    viewport: Viewport,
    pager: Pager,
    history: History,
    activity: Activity,
    spinner: Spinner,
    /// The animation frame shown last.
    frame: usize,
    /// The layout of the last frame.
    drawn: Option<View>,
    /// The state of the conversation shown last.
    printed: u64,
    footer: SessionFooter,
    global: GlobalKeys,
    tasks: Vec<JoinHandle<()>>,
}

/// Sends the first message once the screen is up.
const INITIAL_DELAY: Duration = Duration::from_millis(200);

/// Everything the user can do. Opening a session clears the inline view and
/// counts up `opened`.
fn actions(
    host: Rc<Host>,
    agent: Rc<Agent>,
    modes: Modes,
    (blue, connection): (Rc<BlueNotifications>, Rc<Cell<ServiceStatus>>),
    opened: Rc<Cell<u64>>,
) -> Rc<Actions> {
    let writes = Rc::new(RefCell::new(String::new()));
    Rc::new_cyclic(|actions: &std::rc::Weak<Actions>| {
        let (actions, counter) = (actions.clone(), opened.clone());
        let on_session_selected = move || {
            let Some(actions) = actions.upgrade() else {
                return;
            };
            if !actions.modes.get().is_fullscreen() {
                actions.writes.borrow_mut().push_str("\x1b[2J\x1b[H");
            }
            counter.set(counter.get() + 1);
        };
        Actions {
            local: LocalCommands::new(
                host.clone(),
                agent.clone(),
                blue,
                connection,
                Box::new(on_session_selected),
            ),
            host,
            agent,
            modes: Cell::new(modes),
            writes,
            exit: Cell::new(false),
            question_hidden: Cell::new(false),
        }
    })
}

impl Screen {
    pub fn new(host: Rc<Host>, modes: Modes, size: TerminalSize, appearance: Appearance) -> Self {
        let agent = Agent::live(host.clone());
        Self::with_agent(host, agent, modes, size, appearance)
    }

    pub fn with_agent(
        host: Rc<Host>,
        agent: Rc<Agent>,
        modes: Modes,
        size: TerminalSize,
        appearance: Appearance,
    ) -> Self {
        let (emit, surface) = (agent.clone(), agent.clone());
        let blue = BlueNotifications::new(
            host.clone(),
            fetch_page(host.clone()),
            Box::new(move |message| emit.add_system_event(message)),
            // Blue events must not enter the Red or Plan conversation.
            Box::new(move || surface.view().assistant_id == "autobot"),
        );
        let (connection, polling) = service_status::watch(host.clone());
        let opened = Rc::new(Cell::new(0));
        let actions = actions(
            host,
            agent,
            modes,
            (blue.clone(), connection),
            opened.clone(),
        );
        Self {
            actions,
            size,
            appearance,
            tasks: vec![polling, blue.start()],
            blue,
            opened,
            mode: ScreenMode::Prompt,
            composer: None,
            picker: None,
            question: None,
            asked: Default::default(),
            viewport: Viewport::new(),
            pager: Pager::default(),
            history: History::default(),
            activity: Activity::default(),
            spinner: Spinner::default(),
            frame: 0,
            drawn: None,
            printed: 0,
            footer: SessionFooter::default(),
            global: GlobalKeys::default(),
        }
    }

    /// Restore the saved session and do what the command line asked for.
    pub fn start(&self) {
        let Actions {
            host, agent, local, ..
        } = &*self.actions;
        agent.start();
        if host.env.text("DECEPTICON_RESUME_PICKER") == "true" {
            let (local, agent) = (local.clone(), agent.clone());
            tokio::task::spawn_local(async move {
                if let Err(error) = local.open_sessions(ThreadScope::Current).await {
                    agent.add_system_event(&error.message);
                }
            });
        }
        if let Some(message) = host.env.non_empty("DECEPTICON_INITIAL_MESSAGE") {
            let agent = agent.clone();
            tokio::task::spawn_local(async move {
                tokio::time::sleep(INITIAL_DELAY).await;
                agent.submit(&message);
            });
        }
    }

    fn view(&self) -> View {
        let restoring = self.actions.agent.view().restoring;
        match self.mode {
            _ if restoring => View::Restoring,
            _ if self.actions.modes.get().is_fullscreen() => View::Fullscreen,
            ScreenMode::Transcript => View::InlineTranscript,
            ScreenMode::Prompt => View::Inline,
        }
    }

    /// Open and close the picker, the question and the prompt to match the
    /// state. Returns how bracketed paste changed.
    pub fn sync(&mut self) -> Option<Paste> {
        let view = self.view();
        let agent = self.actions.agent.clone();
        let agent = agent.view();
        let question = agent.active_question.as_ref();
        let asked = (
            agent.assistant_id.clone(),
            question.map(|question| question.source_id.clone()),
        );
        if self.asked != asked {
            self.asked = asked;
            self.actions.question_hidden.set(false);
        }
        self.sync_spinner(view, agent.run_state);
        let request = self.actions.local.picker();
        let picker = request.filter(|_| view != View::Restoring);
        self.sync_picker(picker);
        let question = question.filter(|_| {
            self.picker.is_none()
                && !self.actions.question_hidden.get()
                && matches!(view, View::Fullscreen | View::Inline)
        });
        let current = |shown: &QuestionPicker| {
            question.is_some_and(|question| question.source_id == shown.question().source_id)
        };
        self.question = self
            .question
            .take()
            .filter(current)
            .or_else(|| question.cloned().map(QuestionPicker::new));
        self.sync_composer(view)
    }

    fn sync_picker(&mut self, request: Option<Rc<Picker>>) {
        let current = |shown: &CommandPicker| {
            let request = request.as_ref();
            request.is_some_and(|request| Rc::ptr_eq(request, shown.request()))
        };
        self.picker = self
            .picker
            .take()
            .filter(current)
            .or_else(|| request.clone().map(CommandPicker::new));
    }

    /// Bracketed paste is on while the prompt is shown.
    fn sync_composer(&mut self, view: View) -> Option<Paste> {
        let host = self.actions.host.clone();
        let wanted = view != View::Restoring && self.picker.is_none() && self.question.is_none();
        let engagement = host.env.get("DECEPTICON_ENGAGEMENT");
        let engagement = engagement.unwrap_or_else(|| "default".into());
        let current = |(shown, name, _): &(View, String, Composer)| {
            wanted && *shown == view && *name == engagement
        };
        let old = self.composer.take();
        let had = old.is_some();
        self.composer = old.filter(current);
        let kept = self.composer.is_some();
        if wanted && !kept {
            let composer = Composer::new(host, &engagement);
            self.composer = Some((view, engagement, composer));
        }
        let sequence = match (had && !kept, wanted && !kept) {
            (true, true) => "\x1b[?2004l\x1b[?2004h",
            (true, false) => "\x1b[?2004l",
            (false, true) => "\x1b[?2004h",
            (false, false) => return None,
        };
        Some(Paste {
            on: wanted,
            sequence,
        })
    }

    /// The next time that something changes without an event.
    pub fn deadline(&self) -> Option<Instant> {
        let composer = self.composer.as_ref();
        let deadlines = [
            composer.and_then(|(.., composer)| composer.deadline()),
            self.viewport.deadline(),
            self.spinner.deadline(),
        ];
        deadlines.into_iter().flatten().min()
    }

    /// True if the screen looks different now.
    pub fn tick(&mut self, now: Instant) -> bool {
        let is_due = self.deadline().is_some_and(|deadline| deadline <= now);
        if let Some((.., composer)) = &mut self.composer {
            composer.tick(now);
        }
        self.viewport.tick(now);
        let frame = self.spinner.tick();
        is_due || std::mem::replace(&mut self.frame, frame) != frame
    }

    /// Whether entries wait to be printed, which cannot wait for a frame.
    pub fn has_finished(&self) -> bool {
        let agent = self.actions.agent.view();
        self.view() == View::Inline
            && (agent.events_revision != self.printed || self.drawn != Some(View::Inline))
    }

    /// Save the draft and stop working. The server keeps running.
    pub fn close(&mut self) {
        self.composer = None;
        self.actions.agent.dispose();
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}
