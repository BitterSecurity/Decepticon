use std::{collections::BTreeMap, time::Duration};

use decepticon_ui_api::{
    ConnectionDetails, ConnectionMode, ExecutionEvent, ExecutionIntent, ExecutionRecord,
    ExecutionRunPage, FirstMessage, IntakeStatus, IntakeTurn, Work, WorkApi,
};
use tokio::{
    sync::{mpsc, watch},
    time::sleep,
};

const FIRST_POLL_INTERVAL: Duration = Duration::from_millis(1_500);
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(5);
const BACKOFF_AFTER_IDLE_POLLS: u8 = 3;
const BACKOFF_STEP: Duration = Duration::from_millis(750);
const MAX_NEW_TURNS_PER_POLL: usize = 128;
const MAX_PENDING_RECHECKS_PER_POLL: usize = 16;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppState {
    pub works: Vec<Work>,
    pub active_work: Option<Work>,
    pub first_message: Option<FirstMessage>,
    pub timeline: Vec<IntakeTurn>,
    pub execution_intent: Option<ExecutionIntent>,
    pub execution: ExecutionRecord,
    pub execution_cursors: BTreeMap<String, u64>,
    pub execution_error: Option<String>,
    pub intake_status: Option<IntakeStatus>,
    pub connection_mode: Option<ConnectionMode>,
    pub connection_details: Option<ConnectionDetails>,
    pub loading: bool,
    pub error: Option<String>,
    pub poll_error: Option<String>,
    pub settings_error: Option<String>,
}

impl AppState {
    pub fn begin_refresh(&mut self) {
        self.loading = true;
        self.error = None;
    }

    pub fn set_connection_mode(&mut self, mode: Option<ConnectionMode>) {
        self.connection_mode = mode;
        self.connection_details = None;
    }

    pub fn set_connection_details(&mut self, details: Option<ConnectionDetails>) {
        self.connection_mode = details.as_ref().map(|details| details.mode);
        self.connection_details = details;
    }

    pub fn set_intake_status(&mut self, status: IntakeStatus) {
        self.intake_status = Some(status);
    }

    pub fn replace_works(&mut self, works: Vec<Work>) {
        let active_id = self.active_work.as_ref().map(|work| work.id.as_str());
        self.active_work =
            active_id.and_then(|id| works.iter().find(|work| work.id == id).cloned());
        if self.active_work.is_none() {
            self.clear_work_detail();
        }
        self.works = works;
        self.loading = false;
        self.error = None;
    }

    pub fn upsert_work(&mut self, work: Work) {
        if let Some(existing) = self
            .works
            .iter_mut()
            .find(|existing| existing.id == work.id)
        {
            *existing = work;
        } else {
            self.works.insert(0, work);
        }
    }

    pub fn set_error(&mut self, error: impl Into<String>) {
        self.loading = false;
        self.error = Some(error.into());
    }

    pub fn select_work(&mut self, id: &str) -> bool {
        let Some(work) = self.works.iter().find(|work| work.id == id).cloned() else {
            return false;
        };
        if self
            .active_work
            .as_ref()
            .is_some_and(|active| active.id != work.id)
        {
            self.clear_work_detail();
        }
        self.active_work = Some(work);
        true
    }

    pub fn clear_active_work(&mut self) {
        self.active_work = None;
        self.clear_work_detail();
    }

    fn clear_work_detail(&mut self) {
        self.first_message = None;
        self.timeline.clear();
        self.execution_intent = None;
        self.execution = ExecutionRecord::default();
        self.execution_cursors.clear();
        self.execution_error = None;
        self.poll_error = None;
    }

    pub fn set_first_message(&mut self, first_message: Option<FirstMessage>) {
        self.first_message = first_message;
    }

    pub fn replace_timeline(&mut self, turns: Vec<IntakeTurn>) {
        self.timeline.clear();
        self.merge_timeline(turns);
    }

    /// Merge turn snapshots by sequence, replacing pending snapshots when the
    /// service later fills in assistant content. The resulting timeline is
    /// always ordered and contains one row for each sequence.
    pub fn merge_timeline(&mut self, turns: Vec<IntakeTurn>) -> bool {
        let mut merged = BTreeMap::new();
        for turn in self.timeline.drain(..) {
            merged.insert(turn.sequence, turn);
        }

        let mut changed = false;
        for turn in turns {
            if merged.get(&turn.sequence) != Some(&turn) {
                changed = true;
            }
            merged.insert(turn.sequence, turn);
        }

        self.timeline = merged.into_values().collect();
        changed
    }

    pub fn timeline_cursor(&self) -> i64 {
        self.timeline
            .last()
            .map(|turn| turn.sequence)
            .unwrap_or_default()
    }

    pub fn set_poll_error(&mut self, error: Option<String>) {
        self.poll_error = error;
    }

    pub fn set_execution_intent(&mut self, intent: Option<ExecutionIntent>) {
        if self.execution_intent.as_ref().map(|current| &current.id)
            != intent.as_ref().map(|current| &current.id)
        {
            self.execution = ExecutionRecord::default();
            self.execution_error = None;
        }
        self.execution_intent = intent;
    }

    pub fn execution_cursor(&self, intent_id: &str) -> u64 {
        self.execution_cursors
            .get(intent_id)
            .copied()
            .unwrap_or_default()
    }

    pub fn advance_execution_cursor(&mut self, intent_id: &str, next_after: u64) -> bool {
        let cursor = self
            .execution_cursors
            .entry(intent_id.to_owned())
            .or_default();
        if next_after <= *cursor {
            return false;
        }
        *cursor = next_after;
        true
    }

    pub fn merge_execution_page(&mut self, intent_id: &str, page: ExecutionRunPage) -> bool {
        if self
            .execution_intent
            .as_ref()
            .map(|intent| intent.id.as_str())
            != Some(intent_id)
        {
            return false;
        }
        let cursor = self
            .execution_cursors
            .entry(intent_id.to_owned())
            .or_default();
        let mut merged = BTreeMap::new();
        for event in self.execution.events.drain(..) {
            merged.insert(event.sequence, event);
        }
        let mut changed = self.execution.status.as_deref() != Some(page.status.as_str());
        self.execution.status = Some(page.status);
        for event in page.events {
            if merged.get(&event.sequence) != Some(&event) {
                changed = true;
            }
            merged.insert(event.sequence, event);
        }
        self.execution.events = merged.into_values().collect();
        if page.next_after > *cursor {
            *cursor = page.next_after;
            changed = true;
        }
        changed
    }

    pub async fn refresh_works(&mut self, api: &WorkApi) -> Result<(), String> {
        self.begin_refresh();
        match api.list_all_works().await {
            Ok(works) => {
                self.set_connection_details(api.connection_details().await);
                self.replace_works(works);
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                self.set_error(message.clone());
                Err(message)
            }
        }
    }
}

/// Shared timing and focus policy for intake and execution polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollingBackoff {
    open: bool,
    focused: bool,
    idle_polls: u8,
}

impl Default for PollingBackoff {
    fn default() -> Self {
        Self {
            open: false,
            focused: false,
            idle_polls: 0,
        }
    }
}

impl PollingBackoff {
    pub fn set_open(&mut self, open: bool) {
        if self.open != open {
            self.idle_polls = 0;
        }
        self.open = open;
    }

    pub fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.idle_polls = 0;
        }
        self.focused = focused;
    }

    pub fn interval(&self) -> Option<Duration> {
        if !self.open || !self.focused {
            return None;
        }
        let backoff_steps = self.idle_polls.saturating_sub(BACKOFF_AFTER_IDLE_POLLS - 1);
        Some(
            FIRST_POLL_INTERVAL
                .saturating_add(BACKOFF_STEP.saturating_mul(u32::from(backoff_steps)))
                .min(MAX_POLL_INTERVAL),
        )
    }

    pub fn record_poll(&mut self, new_or_updated_turn: bool) {
        if new_or_updated_turn {
            self.idle_polls = 0;
        } else {
            self.idle_polls = self.idle_polls.saturating_add(1);
        }
    }
}

pub type IntakePollingState = PollingBackoff;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakePollTarget {
    pub work_id: String,
    pub after_sequence: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakePollUpdate {
    pub work_id: String,
    pub turns: Vec<IntakeTurn>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPollTarget {
    pub work_id: String,
    pub intent_id: String,
    pub after_sequence: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionPollUpdate {
    pub work_id: String,
    pub intent_id: String,
    pub status: String,
    pub events: Vec<ExecutionEvent>,
    pub next_after: u64,
    pub error: Option<String>,
}

/// Start one app-level poll task. Setting the target to `None` pauses network
/// work when the intake route closes. Focus changes pause and resume the same
/// task without losing its sequence cursor.
pub fn spawn_intake_poller(
    api: WorkApi,
    mut target_rx: watch::Receiver<Option<IntakePollTarget>>,
    mut focus_rx: watch::Receiver<bool>,
) -> mpsc::UnboundedReceiver<IntakePollUpdate> {
    let (update_tx, update_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut policy = IntakePollingState::default();
        let mut current_work_id: Option<String> = None;
        let mut cursor = 0_i64;
        let mut known_turns = BTreeMap::<i64, IntakeTurn>::new();
        let mut active_on_previous_iteration = false;
        let mut had_poll_error = false;

        loop {
            let target = target_rx.borrow().clone();
            let Some(target) = target else {
                policy.set_open(false);
                current_work_id = None;
                cursor = 0;
                known_turns.clear();
                active_on_previous_iteration = false;
                if !wait_for_poll_control(&mut target_rx, &mut focus_rx).await {
                    break;
                }
                continue;
            };

            if current_work_id.as_deref() != Some(target.work_id.as_str()) {
                current_work_id = Some(target.work_id.clone());
                cursor = target.after_sequence.max(0);
                known_turns.clear();
                policy = IntakePollingState::default();
                active_on_previous_iteration = false;
            } else {
                cursor = cursor.max(target.after_sequence.max(0));
            }

            policy.set_open(true);
            let focused = *focus_rx.borrow();
            policy.set_focused(focused);
            if !focused {
                active_on_previous_iteration = false;
                if !wait_for_poll_control(&mut target_rx, &mut focus_rx).await {
                    break;
                }
                continue;
            }

            if active_on_previous_iteration {
                let delay = policy.interval().unwrap_or(FIRST_POLL_INTERVAL);
                tokio::select! {
                    _ = sleep(delay) => {}
                    changed = target_rx.changed() => {
                        if changed.is_err() { break; }
                        continue;
                    }
                    changed = focus_rx.changed() => {
                        if changed.is_err() { break; }
                        continue;
                    }
                }
            }
            active_on_previous_iteration = true;

            let fetched =
                fetch_intake_changes(&api, &target.work_id, &mut cursor, &mut known_turns).await;
            match fetched {
                Ok(turns) => {
                    policy.record_poll(!turns.is_empty());
                    if (!turns.is_empty() || had_poll_error)
                        && update_tx
                            .send(IntakePollUpdate {
                                work_id: target.work_id,
                                turns,
                                error: None,
                            })
                            .is_err()
                    {
                        break;
                    }
                    had_poll_error = false;
                }
                Err(error) => {
                    policy.record_poll(false);
                    had_poll_error = true;
                    if update_tx
                        .send(IntakePollUpdate {
                            work_id: target.work_id,
                            turns: Vec::new(),
                            error: Some(error),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    update_rx
}

/// Poll a single execution intent while its view is open and focused. The
/// intake poller's backoff and focus policy is shared here to keep behavior in
/// sync across both timelines.
pub fn spawn_execution_poller(
    api: WorkApi,
    mut target_rx: watch::Receiver<Option<ExecutionPollTarget>>,
    mut focus_rx: watch::Receiver<bool>,
) -> mpsc::UnboundedReceiver<ExecutionPollUpdate> {
    let (update_tx, update_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut policy = PollingBackoff::default();
        let mut current_key: Option<(String, String)> = None;
        let mut cursor = 0_u64;
        let mut known_events = BTreeMap::<u64, ExecutionEvent>::new();
        let mut last_status = None::<String>;
        let mut had_poll_error = false;
        let mut active_on_previous_iteration = false;

        loop {
            let target = target_rx.borrow().clone();
            let Some(target) = target else {
                policy.set_open(false);
                current_key = None;
                cursor = 0;
                known_events.clear();
                last_status = None;
                active_on_previous_iteration = false;
                if !wait_for_poll_control(&mut target_rx, &mut focus_rx).await {
                    break;
                }
                continue;
            };

            let key = (target.work_id.clone(), target.intent_id.clone());
            if current_key.as_ref() != Some(&key) {
                current_key = Some(key);
                cursor = target.after_sequence;
                known_events.clear();
                last_status = None;
                policy = PollingBackoff::default();
                active_on_previous_iteration = false;
            } else {
                cursor = cursor.max(target.after_sequence);
            }

            policy.set_open(true);
            policy.set_focused(*focus_rx.borrow());
            if policy.interval().is_none() {
                active_on_previous_iteration = false;
                if !wait_for_poll_control(&mut target_rx, &mut focus_rx).await {
                    break;
                }
                continue;
            }

            if active_on_previous_iteration {
                let delay = policy.interval().unwrap_or(FIRST_POLL_INTERVAL);
                tokio::select! {
                    _ = sleep(delay) => {}
                    changed = target_rx.changed() => {
                        if changed.is_err() { break; }
                        continue;
                    }
                    changed = focus_rx.changed() => {
                        if changed.is_err() { break; }
                        continue;
                    }
                }
            }
            active_on_previous_iteration = true;

            match fetch_execution_changes(&api, &target, &mut cursor, &mut known_events).await {
                Ok((status, events)) => {
                    let changed =
                        last_status.as_deref() != Some(status.as_str()) || !events.is_empty();
                    policy.record_poll(changed);
                    let should_send = changed || had_poll_error;
                    last_status = Some(status.clone());
                    if should_send
                        && update_tx
                            .send(ExecutionPollUpdate {
                                work_id: target.work_id,
                                intent_id: target.intent_id,
                                status,
                                events,
                                next_after: cursor,
                                error: None,
                            })
                            .is_err()
                    {
                        break;
                    }
                    had_poll_error = false;
                }
                Err(error) => {
                    policy.record_poll(false);
                    had_poll_error = true;
                    if update_tx
                        .send(ExecutionPollUpdate {
                            work_id: target.work_id,
                            intent_id: target.intent_id,
                            status: last_status.clone().unwrap_or_else(|| "unknown".into()),
                            events: Vec::new(),
                            next_after: cursor,
                            error: Some(error),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    update_rx
}

async fn wait_for_poll_control<T>(
    target_rx: &mut watch::Receiver<Option<T>>,
    focus_rx: &mut watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        changed = target_rx.changed() => changed.is_ok(),
        changed = focus_rx.changed() => changed.is_ok(),
    }
}

async fn fetch_intake_changes(
    api: &WorkApi,
    work_id: &str,
    cursor: &mut i64,
    known_turns: &mut BTreeMap<i64, IntakeTurn>,
) -> Result<Vec<IntakeTurn>, String> {
    let mut observed = BTreeMap::<i64, IntakeTurn>::new();
    for _ in 0..MAX_NEW_TURNS_PER_POLL {
        let page = api
            .intake_turns_after(work_id, *cursor)
            .await
            .map_err(|error| error.to_string())?;
        if page.is_empty() {
            break;
        }
        for turn in page {
            if turn.sequence <= *cursor {
                return Err("Saved intake timeline did not advance.".into());
            }
            *cursor = turn.sequence;
            observed.insert(turn.sequence, turn);
        }
    }

    // The service's sequence cursor is exclusive. Re-read pending sequences
    // explicitly so an assistant update to any pending turn is visible even
    // while later turns have already been submitted.
    let mut pending_sequences: Vec<i64> = known_turns
        .iter()
        .filter_map(|(sequence, turn)| turn.assistant_content.is_none().then_some(*sequence))
        .collect();
    pending_sequences.extend(
        observed
            .iter()
            .filter_map(|(sequence, turn)| turn.assistant_content.is_none().then_some(*sequence)),
    );
    pending_sequences.sort_unstable();
    pending_sequences.dedup();
    pending_sequences.reverse();
    pending_sequences.truncate(MAX_PENDING_RECHECKS_PER_POLL);
    for sequence in pending_sequences {
        let latest = api
            .intake_turns_after(work_id, sequence.saturating_sub(1))
            .await
            .map_err(|error| error.to_string())?;
        if let Some(turn) = latest.into_iter().find(|turn| turn.sequence == sequence) {
            observed.insert(sequence, turn);
        }
    }

    let mut changed = Vec::new();
    for (sequence, turn) in observed {
        if known_turns.get(&sequence) != Some(&turn) {
            changed.push(turn.clone());
        }
        known_turns.insert(sequence, turn);
    }
    Ok(changed)
}

async fn fetch_execution_changes(
    api: &WorkApi,
    target: &ExecutionPollTarget,
    cursor: &mut u64,
    known_events: &mut BTreeMap<u64, ExecutionEvent>,
) -> Result<(String, Vec<ExecutionEvent>), String> {
    let mut observed = BTreeMap::<u64, ExecutionEvent>::new();
    let mut status = "unknown".to_owned();
    for _ in 0..16 {
        let page = api
            .quantum_run_page(&target.work_id, &target.intent_id, 100, *cursor)
            .await
            .map_err(|error| error.to_string())?;
        status = page.status.clone();
        if page.events.is_empty() {
            break;
        }
        if page.next_after <= *cursor {
            return Err("Saved execution stream did not advance.".into());
        }
        *cursor = page.next_after;
        for event in page.events {
            if event.sequence > *cursor {
                return Err("Saved execution event is beyond its page cursor.".into());
            }
            observed.insert(event.sequence, event);
        }
    }
    let mut changed = Vec::new();
    for (sequence, event) in observed {
        if known_events.get(&sequence) != Some(&event) {
            changed.push(event.clone());
        }
        known_events.insert(sequence, event);
    }
    Ok((status, changed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(id: &str) -> Work {
        Work {
            id: id.into(),
            title: format!("Work {id}"),
            state: "interviewing".into(),
            created_at: "2026-12-30T00:00:00Z".into(),
        }
    }

    fn turn(sequence: i64, assistant: Option<&str>) -> IntakeTurn {
        IntakeTurn {
            sequence,
            id: format!("turn-{sequence}"),
            work_id: "work-one".into(),
            request_id: format!("request-{sequence}"),
            user_content: format!("Question {sequence}"),
            assistant_content: assistant.map(str::to_owned),
            state: if assistant.is_some() {
                "complete"
            } else {
                "pending"
            }
            .into(),
            created_at: format!("2026-12-30T00:00:{sequence:02}Z"),
        }
    }

    fn intent(id: &str) -> ExecutionIntent {
        ExecutionIntent {
            id: id.into(),
            work_id: "work-one".into(),
            client_request_id: "request-one".into(),
            candidate_id: "candidate-one".into(),
            candidate_version: 1,
            turn_id: "turn-one".into(),
            turn_sequence: 1,
            operator_action_id: "action-one".into(),
            roe_sha256: "a".repeat(64),
            policy_sha256: "b".repeat(64),
            sandbox_image: "test-image".into(),
            created_at: "2026-12-30T00:00:00Z".into(),
        }
    }

    fn event(sequence: u64, text: &str) -> ExecutionEvent {
        serde_json::from_value(serde_json::json!({
            "sequence": sequence,
            "kind": "observation",
            "created_at": "2026-12-30T00:00:00Z",
            "content": {"type": "ai_message", "content": text}
        }))
        .expect("valid execution event")
    }

    #[test]
    fn work_selection_survives_refresh_and_updates_work_data() {
        let mut state = AppState::default();
        state.replace_works(vec![work("one"), work("two")]);
        assert!(state.select_work("two"));

        let mut refreshed = work("two");
        refreshed.title = "Updated title".into();
        state.replace_works(vec![work("one"), refreshed.clone()]);

        assert_eq!(state.active_work, Some(refreshed));
        assert_eq!(state.works.len(), 2);
    }

    #[test]
    fn removing_active_work_clears_selection() {
        let mut state = AppState::default();
        state.replace_works(vec![work("one")]);
        assert!(state.select_work("one"));
        state.replace_works(Vec::new());
        assert!(state.active_work.is_none());
        assert!(state.timeline.is_empty());
    }

    #[test]
    fn connection_details_and_mode_are_stored_together() {
        let mut state = AppState::default();
        state.set_connection_details(Some(ConnectionDetails {
            mode: ConnectionMode::Attached,
            port: None,
            endpoint: Some("/tmp/decepticon-work.sock".into()),
        }));
        assert_eq!(state.connection_mode, Some(ConnectionMode::Attached));
        assert_eq!(
            state.connection_details,
            Some(ConnectionDetails {
                mode: ConnectionMode::Attached,
                port: None,
                endpoint: Some("/tmp/decepticon-work.sock".into()),
            })
        );

        state.set_connection_details(Some(ConnectionDetails {
            mode: ConnectionMode::Spawned,
            port: Some(43127),
            endpoint: None,
        }));
        assert_eq!(state.connection_mode, Some(ConnectionMode::Spawned));
        assert_eq!(
            state
                .connection_details
                .as_ref()
                .and_then(|details| details.port),
            Some(43127)
        );
    }

    #[test]
    fn intake_polling_backs_off_and_resets_when_activity_returns() {
        let mut polling = IntakePollingState::default();
        polling.set_open(true);
        polling.set_focused(true);
        assert_eq!(polling.interval(), Some(Duration::from_millis(1_500)));

        for _ in 0..3 {
            polling.record_poll(false);
        }
        assert_eq!(polling.interval(), Some(Duration::from_millis(2_250)));
        for _ in 0..8 {
            polling.record_poll(false);
        }
        assert_eq!(polling.interval(), Some(Duration::from_secs(5)));

        polling.record_poll(true);
        assert_eq!(polling.interval(), Some(Duration::from_millis(1_500)));
    }

    #[test]
    fn intake_polling_pauses_when_closed_or_unfocused_and_resumes_immediately() {
        let mut polling = IntakePollingState::default();
        polling.set_open(true);
        polling.set_focused(true);
        assert!(polling.interval().is_some());

        polling.set_focused(false);
        assert_eq!(polling.interval(), None);
        polling.set_focused(true);
        assert_eq!(polling.interval(), Some(Duration::from_millis(1_500)));

        polling.set_open(false);
        assert_eq!(polling.interval(), None);
    }

    #[test]
    fn merge_updates_pending_turns_without_duplicates_and_orders_by_sequence() {
        let mut state = AppState::default();
        assert!(state.merge_timeline(vec![turn(3, None), turn(1, None)]));
        assert_eq!(
            state
                .timeline
                .iter()
                .map(|turn| turn.sequence)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );

        assert!(state.merge_timeline(vec![turn(2, None), turn(3, Some("Ready")), turn(2, None)]));
        assert_eq!(
            state
                .timeline
                .iter()
                .map(|turn| turn.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            state.timeline[2].assistant_content.as_deref(),
            Some("Ready")
        );

        assert!(!state.merge_timeline(vec![turn(1, None), turn(2, None), turn(3, Some("Ready"))]));
        assert_eq!(state.timeline.len(), 3);
    }

    #[test]
    fn execution_polling_cursor_is_keyed_by_intent_and_pauses_on_focus_loss() {
        let mut state = AppState::default();
        state.set_execution_intent(Some(intent("intent-one")));
        assert!(state.advance_execution_cursor("intent-one", 4));
        assert!(!state.advance_execution_cursor("intent-one", 4));
        assert!(!state.advance_execution_cursor("intent-one", 3));
        assert_eq!(state.execution_cursor("intent-one"), 4);

        let mut polling = PollingBackoff::default();
        polling.set_open(true);
        polling.set_focused(true);
        assert_eq!(polling.interval(), Some(Duration::from_millis(1_500)));
        polling.record_poll(false);
        polling.record_poll(false);
        polling.record_poll(false);
        assert_eq!(polling.interval(), Some(Duration::from_millis(2_250)));
        polling.set_focused(false);
        assert_eq!(polling.interval(), None);
        polling.set_focused(true);
        assert_eq!(polling.interval(), Some(Duration::from_millis(1_500)));

        state.set_execution_intent(Some(intent("intent-two")));
        assert_eq!(state.execution_cursor("intent-one"), 4);
        assert_eq!(state.execution_cursor("intent-two"), 0);
    }

    #[test]
    fn execution_pages_merge_once_in_sequence_order_and_advance_next_after() {
        let mut state = AppState::default();
        state.set_execution_intent(Some(intent("intent-one")));

        assert!(state.merge_execution_page(
            "intent-one",
            ExecutionRunPage {
                status: "running".into(),
                events: vec![event(3, "third"), event(1, "first")],
                next_after: 3,
            },
        ));
        assert!(state.merge_execution_page(
            "intent-one",
            ExecutionRunPage {
                status: "running".into(),
                events: vec![event(2, "second"), event(3, "third")],
                next_after: 3,
            },
        ));
        assert_eq!(
            state
                .execution
                .events
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(!state.merge_execution_page(
            "intent-one",
            ExecutionRunPage {
                status: "running".into(),
                events: vec![event(1, "first"), event(2, "second"), event(3, "third")],
                next_after: 3,
            },
        ));
        assert_eq!(state.execution_cursor("intent-one"), 3);
    }
}
