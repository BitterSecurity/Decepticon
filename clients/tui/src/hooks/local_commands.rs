//! Commands that combine the agent, Blue and session state.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;

use super::agent::{Agent, RunState};
use super::blue_notifications::BlueNotifications;
use super::service_status::ServiceStatus;
use crate::commands::blue::inbox::{InboxView, review_blue_inbox};
use crate::commands::blue::service::read_sensor_state;
use crate::commands::doctor::{DoctorReport, format_doctor_report, read_session_doctor};
use crate::commands::types::{LocalCommand, Picker, PickerOption};
use crate::error::Result;
use crate::host::Host;
use crate::js;
use crate::utils::export_session::{SessionSnapshot, export_session};
use crate::utils::thread_store::{
    ThreadEntry, ThreadListOptions, ThreadScope, claim_legacy_thread, list_threads,
};

const AUTOMATIC_ROUTING: &str = "automatic provider routing (no session override)";
static EDIT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?s)^edit\s+([0-9]+)\s+(.+)$").ok());

pub struct LocalCommands {
    pub host: Rc<Host>,
    pub agent: Rc<Agent>,
    pub blue: Rc<BlueNotifications>,
    pub connection: Rc<Cell<ServiceStatus>>,
    /// Called before another session replaces the conversation.
    pub on_session_selected: Box<dyn Fn()>,
    picker: RefCell<Option<Rc<Picker>>>,
}

impl LocalCommands {
    pub fn new(
        host: Rc<Host>,
        agent: Rc<Agent>,
        blue: Rc<BlueNotifications>,
        connection: Rc<Cell<ServiceStatus>>,
        on_session_selected: Box<dyn Fn()>,
    ) -> Rc<Self> {
        Rc::new(Self {
            host,
            agent,
            blue,
            connection,
            on_session_selected,
            picker: RefCell::default(),
        })
    }

    pub fn picker(&self) -> Option<Rc<Picker>> {
        Ref::map(self.picker.borrow(), |picker| picker).clone()
    }

    pub fn set_picker(&self, picker: Option<Picker>) {
        *self.picker.borrow_mut() = picker.map(Rc::new);
        self.host.redraw.notify_one();
    }

    fn say(&self, message: &str) {
        self.agent.add_system_event(message);
    }

    pub async fn run(self: &Rc<Self>, command: LocalCommand, args: &str) {
        let result = match command {
            LocalCommand::Status => {
                self.say(&self.status());
                Ok(())
            }
            LocalCommand::Doctor => {
                self.doctor().await;
                Ok(())
            }
            LocalCommand::Sessions => self.sessions(args).await,
            LocalCommand::Export => self.export(args),
            LocalCommand::Queue => {
                self.queue(js::trim(args));
                Ok(())
            }
            LocalCommand::Alerts => self.inbox(&format!("inbox {args}")).await,
            LocalCommand::BlueInbox => self.inbox(args).await,
        };
        if let Err(error) = result {
            self.say(&format!("/{}: {}", command.name(), error.message));
        }
    }

    fn setting(&self, name: &str, fallback: &str) -> String {
        self.host
            .env
            .non_empty(name)
            .unwrap_or_else(|| fallback.into())
    }

    fn status(&self) -> String {
        let (agent, blue) = (self.agent.view(), self.blue.view());
        let connection = self.connection.get();
        let model = Some(self.host.model_override()).filter(|model| !model.is_empty());
        let mut lines = vec![
            format!("Decepticon {}", self.host.version()),
            format!(
                "Engagement: {}",
                self.setting("DECEPTICON_ENGAGEMENT", "not selected")
            ),
            format!(
                "Agent: {} · Run: {}",
                agent.assistant_id,
                agent.run_state.as_str()
            ),
            format!("Model: {}", model.as_deref().unwrap_or(AUTOMATIC_ROUTING)),
            format!(
                "Session: {} · LangGraph: {}",
                agent.thread_id.as_deref().unwrap_or("not started"),
                connection.as_str()
            ),
            format!(
                "Blue: {} · Collector: {} · AI: {} · Unread: {}",
                blue.status.as_str(),
                blue.collector_status,
                blue.ai_status,
                blue.unread_count
            ),
        ];
        lines.extend(
            blue.error
                .iter()
                .map(|error| format!("Blue connection: {error}")),
        );
        if connection == ServiceStatus::Disconnected {
            lines.push(
                "Run decepticon doctor on the host, then /resume and select the saved session."
                    .into(),
            );
        }
        lines.push(
            "Leaving the chat keeps services running. Use decepticon stop on the host to stop them.".into(),
        );
        lines.join("\n")
    }

    async fn doctor(&self) {
        let text = |name: &str| self.host.env.text(name);
        let mut report = {
            let agent = self.agent.view();
            DoctorReport {
                version: self.host.version(),
                engagement: text("DECEPTICON_ENGAGEMENT"),
                target: text("DECEPTICON_TARGET"),
                target_type: text("DECEPTICON_TARGET_TYPE"),
                authorization_confirmed: text("DECEPTICON_AUTHORIZATION_CONFIRMED") == "true",
                workflow_id: text("DECEPTICON_WORKFLOW_ID"),
                workflow_version: text("DECEPTICON_WORKFLOW_VERSION"),
                planning_workflow_id: text("DECEPTICON_PLANNING_WORKFLOW_ID"),
                planning_workflow_version: text("DECEPTICON_PLANNING_WORKFLOW_VERSION"),
                assistant_id: agent.assistant_id.clone(),
                run_state: agent.run_state.as_str().into(),
                model_override: self.host.model_override(),
                thread_id: agent.thread_id.clone().unwrap_or_default(),
                connection: self.connection.get().as_str().into(),
                budget_usage: agent.budget_usage,
                ..DoctorReport::default()
            }
        };
        let thread = Some(report.thread_id.as_str()).filter(|id| !id.is_empty());
        let live = read_session_doctor(&self.host, thread).await;
        report.plugin_resolution = live.plugin_resolution.clone();
        report.live = Some(live);
        self.say(&format_doctor_report(&report));
    }

    async fn sessions(self: &Rc<Self>, args: &str) -> Result<()> {
        let scope = match js::trim(args) {
            "" => Some(ThreadScope::Current),
            name => ThreadScope::parse(name),
        };
        match scope {
            Some(scope) => self.open_sessions(scope).await,
            None => {
                self.say("Usage: /sessions [all | legacy]");
                Ok(())
            }
        }
    }

    fn session_refusal(&self) -> Option<&'static str> {
        let agent = self.agent.view();
        if agent.run_state != RunState::Idle && agent.run_state != RunState::Paused {
            Some(
                "Pause or finish the active run before switching sessions. Send a follow-up message to continue a paused conversation.",
            )
        } else if !agent.queued.is_empty() {
            Some("Handle waiting messages with /queue before switching sessions.")
        } else {
            None
        }
    }

    /// Offer the saved conversations; a legacy one must be linked first.
    pub async fn open_sessions(self: &Rc<Self>, scope: ThreadScope) -> Result<()> {
        if let Some(refusal) = self.session_refusal() {
            self.say(refusal);
            return Ok(());
        }
        let saved = list_threads(
            &self.host,
            ThreadListOptions {
                scope,
                ..Default::default()
            },
        )
        .await?;
        if saved.is_empty() {
            self.say("No sessions found in this view. Use /sessions all or /sessions legacy for older conversations.");
            return Ok(());
        }
        let shown = match scope {
            ThreadScope::Current => self.setting("DECEPTICON_ENGAGEMENT", "current workspace"),
            scope => scope.as_str().into(),
        };
        let options = saved.iter().map(session_option).collect();
        let local = self.clone();
        self.set_picker(Some(Picker {
            title: format!("Sessions · {shown}"),
            options,
            on_select: Rc::new(move |id| {
                if saved
                    .iter()
                    .any(|entry| entry.thread_id == id && entry.legacy_metadata)
                {
                    local.confirm_legacy(id);
                } else {
                    local.open_session(&id);
                }
                Box::pin(std::future::ready(Ok(())))
            }),
        }));
        Ok(())
    }

    fn open_session(&self, id: &str) {
        (self.on_session_selected)();
        self.agent.resume(Some(id), true);
    }

    fn confirm_legacy(self: &Rc<Self>, id: String) {
        let local = self.clone();
        let engagement = self.setting("DECEPTICON_ENGAGEMENT", "this workspace");
        self.set_picker(Some(Picker {
            title: format!("Link legacy conversation to {engagement}?"),
            options: vec![
                PickerOption::new("Cancel", "cancel")
                    .describe("Keep the legacy conversation unchanged"),
                PickerOption::new("Link and open this conversation", "claim").describe(
                    "Only choose this if the conversation belongs to the current engagement",
                ),
            ],
            on_select: Rc::new(move |choice| {
                let (local, id) = (local.clone(), id.clone());
                Box::pin(async move {
                    if choice == "claim" {
                        claim_legacy_thread(&local.host, &id).await?;
                        local.open_session(&id);
                    }
                    Ok(())
                })
            }),
        }));
    }

    fn export(&self, args: &str) -> Result<()> {
        let filename = {
            let agent = self.agent.view();
            let snapshot = SessionSnapshot {
                engagement: &self.setting("DECEPTICON_ENGAGEMENT", "unscoped"),
                assistant: &agent.assistant_id,
                thread_id: agent.thread_id.as_deref(),
                events: &agent.events,
            };
            export_session(&self.host.env, args, &snapshot)?
        };
        self.say(&format!(
            "Conversation exported to {filename} (owner-only permissions)."
        ));
        Ok(())
    }

    fn queue(self: &Rc<Self>, args: &str) {
        let queued = self.agent.view().queued.clone();
        let edit = EDIT.as_ref().and_then(|pattern| pattern.captures(args));
        if args == "clear" {
            self.agent.clear_queued_message();
        } else if let Some(edit) = edit {
            let position = edit[1]
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1));
            match position.filter(|index| *index < queued.len()) {
                Some(index) => self.agent.edit_queued_message(index, &edit[2]),
                None => self.say("No queued message at that index."),
            }
        } else if !args.is_empty() {
            self.say("Usage: /queue | /queue clear | /queue edit <number> <message>");
        } else if queued.is_empty() {
            self.say("No waiting messages.");
        } else {
            self.open_queue(queued);
        }
    }

    fn open_queue(self: &Rc<Self>, queued: Vec<String>) {
        let option = |(index, message): (usize, &String)| {
            let label = format!("{}. {}", index + 1, message.replace('\n', " ↵ "));
            PickerOption::new(label, index.to_string()).describe("Remove this waiting message")
        };
        let options = queued.iter().enumerate().map(option).collect();
        let agent = self.agent.clone();
        self.set_picker(Some(Picker {
            title: "Waiting messages · select to remove · /queue edit N <message> to edit".into(),
            options,
            on_select: Rc::new(move |value| {
                let unchanged = agent.view().queued == queued;
                match value.parse() {
                    Ok(index) if unchanged => agent.remove_queued_message(index),
                    _ => agent.add_system_event("The queue changed while the picker was open. Reopen /queue to select a waiting message."),
                }
                Box::pin(std::future::ready(Ok(())))
            }),
        }));
    }

    async fn inbox(self: &Rc<Self>, command: &str) -> Result<()> {
        let wants_sensor = command
            .strip_prefix("inbox")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(js::is_space));
        let sensor = if wants_sensor {
            Some(read_sensor_state(&self.host).await)
        } else {
            None
        };
        let (agent, blue, local) = (self.agent.clone(), self.blue.clone(), self.clone());
        let state = self.blue.view().clone();
        let view = InboxView {
            blue: state,
            sensor,
            acknowledge: Box::new(move || blue.acknowledge()),
            emit: Rc::new(move |message| agent.add_system_event(message)),
            open_picker: Box::new(move |picker| local.set_picker(Some(picker))),
        };
        review_blue_inbox(&self.host, command, &view)
    }
}

fn session_option(entry: &ThreadEntry) -> PickerOption {
    let engagement = entry
        .engagement_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(if entry.legacy_metadata {
            "legacy: workspace unverified"
        } else {
            "unscoped"
        });
    PickerOption::new(&entry.title, &entry.thread_id).describe(format!(
        "{engagement} · {} · {}",
        entry.assistant_id, entry.last_used
    ))
}
