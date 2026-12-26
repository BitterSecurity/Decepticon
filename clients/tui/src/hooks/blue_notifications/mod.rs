//! Polls the Blue monitor and surfaces its conclusions in the conversation.

mod format;
mod parse;

pub use format::{format_blue_notification, format_blue_notification_details};
pub use parse::{BlueEvidence, BlueNotification, BluePayload};

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexSet;
use serde_json::Value;
use tokio::time::{Instant, MissedTickBehavior};

use crate::api::ApiFuture;
use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::{Redirect, Request};
use crate::signal::AbortSignal;
use crate::utils::blue_cursor::{BlueCursor, read_blue_cursor, write_blue_cursor};
use crate::utils::blue_text::blue_display_text;
use parse::{PAGE_LIMIT, Page, parse_page};

const RETAINED: usize = 500;
const INLINE: usize = 5;
const MAX_PAGES: usize = 10;
const INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlueStatus {
    #[default]
    Unknown,
    Connected,
    Disconnected,
    Unavailable,
}

impl BlueStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlueState {
    pub status: BlueStatus,
    pub notifications: Vec<BlueNotification>,
    pub unread_count: usize,
    pub last_sequence: u64,
    /// `unknown`, `healthy` or `gap`.
    pub collector_status: &'static str,
    /// `unknown`, `healthy` or `error`.
    pub ai_status: &'static str,
    pub error: Option<String>,
}

impl Default for BlueState {
    fn default() -> Self {
        Self {
            status: BlueStatus::Unknown,
            notifications: Vec::new(),
            unread_count: 0,
            last_sequence: 0,
            collector_status: "unknown",
            ai_status: "unknown",
            error: None,
        }
    }
}

/// Raw detections stay out of the conversation; they are kept for `/alerts`.
fn is_inline(kind: &str) -> bool {
    kind != "detected"
}

/// Fetches one page of the monitor's notifications by URL.
pub type FetchPage = Box<dyn Fn(String) -> ApiFuture<Value>>;

pub struct BlueNotifications {
    host: Rc<Host>,
    url: String,
    fetch: FetchPage,
    emit: Box<dyn Fn(&str)>,
    /// Whether Blue events may enter the current conversation.
    surface: Box<dyn Fn() -> bool>,
    state: RefCell<BlueState>,
    cursor: Cell<BlueCursor>,
}

/// Poll position and backoff, kept across polls.
#[derive(Default)]
struct Poller {
    after: u64,
    revisions: IndexSet<String>,
    connected: bool,
    disconnected: bool,
    failures: u32,
    next_poll: Option<Instant>,
}

/// Notifications to show after the current poll.
#[derive(Default)]
struct Inline {
    shown: Vec<BlueNotification>,
    count: usize,
}

/// `fetch` with the monitor's timeout; redirects are refused.
pub fn fetch_page(host: Rc<Host>) -> FetchPage {
    Box::new(move |url| {
        let host = host.clone();
        Box::pin(async move {
            let request = Request::get(url).redirect(Redirect::Error);
            let response = host
                .http
                .fetch(request, &AbortSignal::timeout(Duration::from_secs(3)))
                .await?;
            if !response.ok() {
                return Err(Error::named(
                    "NetworkError",
                    format!("Blue monitor HTTP {}", response.status()),
                ));
            }
            response.json().await
        })
    })
}

impl BlueNotifications {
    pub fn new(
        host: Rc<Host>,
        fetch: FetchPage,
        emit: Box<dyn Fn(&str)>,
        surface: Box<dyn Fn() -> bool>,
    ) -> Rc<Self> {
        let url = crate::commands::blue::service::monitor_url(&host);
        let url = url.strip_suffix('/').unwrap_or(&url).to_owned();
        Rc::new(Self {
            host,
            url,
            fetch,
            emit,
            surface,
            state: RefCell::default(),
            cursor: Cell::default(),
        })
    }

    pub fn view(&self) -> Ref<'_, BlueState> {
        self.state.borrow()
    }

    fn update(&self, change: impl FnOnce(&mut BlueState)) {
        let before = self.state.borrow().clone();
        change(&mut self.state.borrow_mut());
        if *self.state.borrow() != before {
            self.host.redraw.notify_one();
        }
    }

    fn emit(&self, message: &str) {
        if (self.surface)() {
            (self.emit)(message);
        }
    }

    fn persist(&self) {
        if let Err(error) = write_blue_cursor(&self.host.env, &self.url, self.cursor.get()) {
            self.update(|state| {
                state.error = Some(format!("Blue cursor save failed: {}", error.message))
            });
        }
    }

    /// Mark everything seen so far as read.
    pub fn acknowledge(&self) {
        let after = self.cursor.get().after;
        self.cursor.set(BlueCursor {
            after,
            acknowledged: after,
        });
        self.update(|state| state.unread_count = 0);
        self.persist();
    }

    /// Poll every second until the task is aborted.
    pub fn start(self: &Rc<Self>) -> tokio::task::JoinHandle<()> {
        let blue = self.clone();
        tokio::task::spawn_local(async move {
            let loaded = read_blue_cursor(&blue.host.env, &blue.url);
            blue.update(|state| match loaded {
                Ok(cursor) => {
                    blue.cursor.set(cursor);
                    state.last_sequence = cursor.after;
                }
                Err(error) => {
                    state.error = Some(format!("Blue cursor load failed: {}", error.message))
                }
            });
            // Refill the review window without repeating it in the conversation.
            let after = blue.cursor.get().after.saturating_sub(RETAINED as u64);
            let mut poller = Poller {
                after,
                ..Poller::default()
            };
            let mut interval = tokio::time::interval(INTERVAL);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if poller.next_poll.is_none_or(|next| Instant::now() >= next) {
                    blue.poll(&mut poller).await;
                }
            }
        })
    }

    async fn poll(&self, poller: &mut Poller) {
        let mut inline = Inline::default();
        for _ in 0..MAX_PAGES {
            match self.read_page(poller).await {
                Ok(page) => {
                    if self.apply_page(page, poller, &mut inline) {
                        break;
                    }
                }
                Err(error) => {
                    self.fail(poller, &error);
                    break;
                }
            }
        }
        if inline.count > inline.shown.len() {
            let hidden = inline.count - inline.shown.len();
            self.emit(&format!(
                "[Blue Cell] {hidden} earlier updates are in /alerts."
            ));
        }
        let language = self
            .host
            .env
            .non_empty("DECEPTICON_LANGUAGE")
            .unwrap_or_else(|| "en".into());
        for notification in &inline.shown {
            self.emit(&format_blue_notification(notification, &language));
        }
    }

    async fn read_page(&self, poller: &Poller) -> Result<Page> {
        let url = format!(
            "{}/notifications?after={}&limit={PAGE_LIMIT}",
            self.url, poller.after
        );
        parse_page(&(self.fetch)(url).await?)
    }

    /// Add one page; true when polling is up to date.
    fn apply_page(&self, page: Page, poller: &mut Poller, inline: &mut Inline) -> bool {
        poller.connected = true;
        poller.disconnected = false;
        poller.failures = 0;
        poller.next_poll = None;
        let seen = self.cursor.get().after;
        let next_after = page.next_after.filter(|_| poller.after >= seen);
        if page
            .latest_seq
            .or(next_after)
            .is_some_and(|high| high < seen)
        {
            self.reset(poller, inline);
            return false;
        }
        let retained = self.retain(page.notifications, poller, inline, seen);
        let cursor = BlueCursor {
            after: seen.max(poller.after),
            ..self.cursor.get()
        };
        self.cursor.set(cursor);
        self.update(|state| show(state, retained, cursor));
        if cursor.after != seen {
            self.persist();
        }
        if !page.has_more {
            poller.after = cursor.after;
        }
        !page.has_more
    }

    /// The receiver was replaced: its sequence restarted below the cursor.
    fn reset(&self, poller: &mut Poller, inline: &mut Inline) {
        self.cursor.set(BlueCursor::default());
        poller.after = 0;
        poller.revisions.clear();
        *inline = Inline::default();
        self.update(|state| {
            state.notifications.clear();
            state.unread_count = 0;
            state.collector_status = "gap";
            state.ai_status = "unknown";
            state.last_sequence = 0;
        });
        self.emit("[Blue Cell] Receiver sequence reset; observation continuity needs review.");
        self.persist();
    }

    /// New notifications in order, without repeated revisions.
    fn retain(
        &self,
        mut notifications: Vec<BlueNotification>,
        poller: &mut Poller,
        inline: &mut Inline,
        seen: u64,
    ) -> Vec<BlueNotification> {
        notifications.sort_by_key(|notification| notification.seq);
        notifications.retain(|notification| {
            if notification.seq <= poller.after {
                return false;
            }
            poller.after = notification.seq;
            if !poller.revisions.insert(revision(notification)) {
                return false;
            }
            if poller.revisions.len() > RETAINED {
                poller.revisions.shift_remove_index(0);
            }
            if notification.seq > seen && is_inline(notification.kind) {
                if inline.shown.len() == INLINE {
                    inline.shown.remove(0);
                }
                inline.shown.push(notification.clone());
                inline.count += 1;
            }
            true
        });
        notifications
    }

    /// The Blue stack is optional, so back off while it is unavailable.
    fn fail(&self, poller: &mut Poller, error: &Error) {
        let message = blue_display_text(&error.message, 160);
        self.update(|state| {
            state.status = if poller.connected {
                BlueStatus::Disconnected
            } else {
                BlueStatus::Unavailable
            };
            state.error = Some(message.clone());
            state.collector_status = "unknown";
            state.ai_status = "unknown";
        });
        if poller.connected && !poller.disconnected {
            self.emit(&format!("[Blue Cell] Monitor disconnected: {message}"));
        }
        poller.disconnected = true;
        poller.failures = (poller.failures + 1).min(7);
        if poller.failures >= 2 {
            let delay = (1000 << (poller.failures - 2)).min(30_000);
            poller.next_poll = Some(Instant::now() + Duration::from_millis(delay));
        }
    }
}

fn revision(notification: &BlueNotification) -> String {
    let BlueNotification { kind, payload, .. } = notification;
    match &payload.revision {
        Some(revision) => format!("{:?}", (&payload.id, kind, revision)),
        None => format!("{:?}", (&payload.id, kind, payload)),
    }
}

fn show(state: &mut BlueState, retained: Vec<BlueNotification>, cursor: BlueCursor) {
    state.status = BlueStatus::Connected;
    state.error = None;
    state.last_sequence = cursor.after;
    for notification in &retained {
        match notification.kind {
            "coverage_gap" => state.collector_status = "gap",
            "coverage_restored" => state.collector_status = "healthy",
            "watch_error" | "analysis_error" => state.ai_status = "error",
            "assessment" | "watch_alert" => state.ai_status = "healthy",
            _ => {}
        }
        state.unread_count += usize::from(notification.seq > cursor.acknowledged);
    }
    state.notifications.extend(retained);
    let excess = state.notifications.len().saturating_sub(RETAINED);
    state.notifications.drain(..excess);
}

#[cfg(test)]
mod tests;
