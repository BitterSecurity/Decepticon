//! The grouped incident timeline, its bookmarks and its picker.

use std::rc::Rc;

use indexmap::IndexSet;

use super::service::SensorState;
use crate::commands::types::{Picker, PickerOption};
use crate::error::{Error, Result};
use crate::hooks::blue_notifications::{
    BlueNotification, BlueState, BlueStatus, format_blue_notification_details,
};
use crate::host::Host;
use crate::js;
use crate::utils::blue_bookmarks::{
    blue_bookmark_scope, is_blue_incident_id, read_blue_bookmarks, set_blue_bookmark,
};
use crate::utils::blue_text::blue_display_text;

const DETAIL_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    Incident,
    Coverage,
    Watch,
}

/// The retained updates of one incident, coverage or watch identity.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineGroup {
    pub id: String,
    pub kind: GroupKind,
    pub entries: Vec<BlueNotification>,
    pub severity: Option<String>,
    pub rule: Option<String>,
}

impl TimelineGroup {
    fn latest(&self) -> u64 {
        self.entries.last().map_or(0, |entry| entry.seq)
    }

    fn label(&self) -> String {
        let latest = self
            .entries
            .last()
            .map(|entry| entry.kind.replace('_', " "))
            .unwrap_or_default();
        match self.kind {
            GroupKind::Coverage => format!("Coverage · {latest}"),
            GroupKind::Watch => "Watch · AI watch failed".into(),
            GroupKind::Incident => {
                let severity = self
                    .severity
                    .as_deref()
                    .unwrap_or("incident")
                    .to_uppercase();
                format!("{severity} · {}", self.rule.as_deref().unwrap_or(&latest))
            }
        }
    }
}

/// Groups by identity, newest activity first; severity and rule are the last
/// known ones.
pub fn group_blue_timeline(notifications: &[BlueNotification]) -> Vec<TimelineGroup> {
    let mut ordered: Vec<&BlueNotification> = notifications.iter().collect();
    ordered.sort_by_key(|notice| notice.seq);
    let mut groups: Vec<TimelineGroup> = Vec::new();
    for notice in ordered {
        let kind = match notice.kind {
            "coverage_gap" | "coverage_restored" => GroupKind::Coverage,
            "watch_error" => GroupKind::Watch,
            _ => GroupKind::Incident,
        };
        let known = groups
            .iter()
            .position(|group| group.kind == kind && group.id == notice.payload.id);
        let index = known.unwrap_or_else(|| {
            let id = notice.payload.id.clone();
            groups.push(TimelineGroup {
                id,
                kind,
                entries: Vec::new(),
                severity: None,
                rule: None,
            });
            groups.len() - 1
        });
        let group = &mut groups[index];
        group.entries.push(notice.clone());
        let latest = |new: &Option<String>, old: Option<String>| {
            new.clone().filter(|text| !text.is_empty()).or(old)
        };
        group.severity = latest(&notice.payload.severity, group.severity.take());
        group.rule = latest(&notice.payload.rule_id, group.rule.take());
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.latest()));
    groups
}

pub struct InboxView {
    pub blue: BlueState,
    /// Only read for the inbox itself.
    pub sensor: Option<SensorState>,
    pub acknowledge: Box<dyn Fn()>,
    pub emit: Rc<dyn Fn(&str)>,
    pub open_picker: Box<dyn Fn(Picker)>,
}

/// Run `inbox [id]`, `bookmarks`, `bookmark <id>` or `unbookmark <id>`.
pub fn review_blue_inbox(host: &Host, command: &str, view: &InboxView) -> Result<()> {
    let command = js::trim(command);
    let action = js::split_space(command)[0];
    let id = js::trim(&command[action.len()..]);
    let valid = match action {
        "bookmark" | "unbookmark" => is_blue_incident_id(id),
        "bookmarks" => id.is_empty(),
        "inbox" => true,
        _ => false,
    };
    if !valid {
        (view.emit)(
            "Usage: /blue inbox [incident-id] | /blue bookmarks | /blue bookmark <incident-id> | /blue unbookmark <incident-id>",
        );
        return Ok(());
    }
    let groups = group_blue_timeline(&view.blue.notifications);
    if matches!(action, "bookmark" | "unbookmark") {
        return change_bookmark(host, id, action == "bookmark", &groups, view);
    }
    let scope = blue_bookmark_scope(host);
    let bookmarks = scope
        .as_ref()
        .and_then(|scope| match read_blue_bookmarks(scope) {
            Ok(bookmarks) => Some(bookmarks),
            Err(error) => {
                (view.emit)(&error.message);
                None
            }
        });
    let review = Review {
        groups,
        bookmarks,
        emit: view.emit.clone(),
    };
    if action == "inbox" {
        review.open_inbox(id, view);
    } else if scope.is_none() {
        (view.emit)("Select an engagement to see Blue bookmarks.");
    } else {
        review.open_bookmarks(view);
    }
    Ok(())
}

fn change_bookmark(
    host: &Host,
    id: &str,
    save: bool,
    groups: &[TimelineGroup],
    view: &InboxView,
) -> Result<()> {
    let scope = blue_bookmark_scope(host)
        .ok_or_else(|| Error::new("Select an engagement before changing Blue bookmarks."))?;
    if save
        && !groups
            .iter()
            .any(|group| group.kind == GroupKind::Incident && group.id == id)
    {
        return Err(Error::new(
            "Only an incident in the retained Blue timeline can be bookmarked.",
        ));
    }
    set_blue_bookmark(&scope, id, save)?;
    (view.emit)(&format!(
        "Blue bookmark {}: {id}.",
        if save { "saved" } else { "removed" }
    ));
    Ok(())
}

/// What the picker's selection needs after the command returned.
struct Review {
    groups: Vec<TimelineGroup>,
    /// `None` without an engagement or when they cannot be read.
    bookmarks: Option<IndexSet<String>>,
    emit: Rc<dyn Fn(&str)>,
}

impl Review {
    fn is_saved(&self, id: &str) -> bool {
        self.bookmarks
            .as_ref()
            .is_some_and(|bookmarks| bookmarks.contains(id))
    }

    fn incident(&self, id: &str) -> Option<&TimelineGroup> {
        self.groups
            .iter()
            .find(|group| group.kind == GroupKind::Incident && group.id == id)
    }

    fn show(&self, id: &str, group: Option<&TimelineGroup>) {
        let saved =
            group.is_none_or(|group| group.kind == GroupKind::Incident) && self.is_saved(id);
        let star = if saved { "★ " } else { "" };
        let shown = blue_display_text(id, 128);
        let Some(group) = group else {
            let hint = if saved {
                format!("\n/blue unbookmark {id}")
            } else {
                String::new()
            };
            (self.emit)(&format!(
                "{star}{shown}\nNo retained timeline details for this ID. /blue incidents lists incidents stored by the monitor.{hint}"
            ));
            return;
        };
        let count = group.entries.len();
        let hidden = count.saturating_sub(DETAIL_LIMIT);
        let mut sections = vec![format!("{star}{} · {shown}", group.label())];
        if hidden > 0 {
            sections.push(format!(
                "Showing the latest {DETAIL_LIMIT} of {count} retained updates."
            ));
        }
        sections.extend(
            group.entries[hidden..]
                .iter()
                .map(format_blue_notification_details),
        );
        if group.kind == GroupKind::Incident && self.bookmarks.is_some() && is_blue_incident_id(id)
        {
            sections.push(format!(
                "/blue {} {id}",
                if saved { "unbookmark" } else { "bookmark" }
            ));
        }
        (self.emit)(&sections.join("\n\n"));
    }

    fn open_bookmarks(self, view: &InboxView) {
        // A read failure was already reported.
        let Some(bookmarks) = &self.bookmarks else {
            return;
        };
        if bookmarks.is_empty() {
            (view.emit)("No Blue bookmarks for this engagement. Use /blue bookmark <incident-id>.");
            return;
        }
        let option = |id: &String| {
            let group = self.incident(id);
            let label = group.map_or_else(|| "Incident".into(), TimelineGroup::label);
            let latest = group.map_or_else(
                || format!("{id} · timeline not retained"),
                |group| format!("{id} · latest #{}", group.latest()),
            );
            PickerOption::new(format!("★ {label}"), id).describe(latest)
        };
        let options = bookmarks.iter().rev().map(option).collect();
        (view.open_picker)(Picker {
            title: "Blue bookmarks · select to review".into(),
            options,
            on_select: Rc::new(move |id| {
                self.show(&id, self.incident(&id));
                Box::pin(std::future::ready(Ok(())))
            }),
        });
    }

    fn open_inbox(self, id: &str, view: &InboxView) {
        (view.emit)(&status_text(view));
        if !id.is_empty() {
            let group = self
                .incident(id)
                .or_else(|| self.groups.iter().find(|group| group.id == id));
            self.show(id, group);
            return;
        }
        if self.groups.is_empty() {
            (view.emit)(match view.blue.status {
                BlueStatus::Connected => "No Blue updates in the retained timeline.",
                BlueStatus::Unknown => {
                    "No retained Blue updates; the monitor status is not known yet."
                }
                _ => "No retained Blue updates; the monitor cannot be reached.",
            });
            return;
        }
        (view.acknowledge)();
        let options = self
            .groups
            .iter()
            .enumerate()
            .map(|(index, group)| self.inbox_option(index, group))
            .collect();
        (view.open_picker)(Picker {
            title: "Blue incident inbox · newest activity first".into(),
            options,
            on_select: Rc::new(move |value| {
                if let Some(group) = value
                    .parse()
                    .ok()
                    .and_then(|index: usize| self.groups.get(index))
                {
                    self.show(&group.id, Some(group));
                }
                Box::pin(std::future::ready(Ok(())))
            }),
        });
    }

    fn inbox_option(&self, index: usize, group: &TimelineGroup) -> PickerOption {
        let star = if group.kind == GroupKind::Incident && self.is_saved(&group.id) {
            "★ "
        } else {
            ""
        };
        let count = group.entries.len();
        PickerOption::new(format!("{star}{}", group.label()), index.to_string()).describe(format!(
            "{} · latest #{} · {count} update{}",
            blue_display_text(&group.id, 48),
            group.latest(),
            if count == 1 { "" } else { "s" }
        ))
    }
}

fn status_text(view: &InboxView) -> String {
    let unknown = SensorState {
        connected: false,
        collector_ready: None,
    };
    let sensor = match &view.sensor {
        Some(sensor) => sensor.to_string(),
        None => "Sensor: unknown · Collector: unknown".into(),
    };
    let gap = view.blue.collector_status == "gap";
    let mut status = format!("Blue monitor: {} · {sensor}", view.blue.status.as_str());
    if gap {
        status.push_str(" · Observation gap reported");
    }
    let ready = view.sensor.unwrap_or(unknown).collector_ready == Some(true);
    if view.blue.status != BlueStatus::Connected || !ready || gap {
        status.push_str("\nCoverage may be incomplete; no updates does not mean no incidents.");
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::blue_notifications::BluePayload;

    fn notice(
        seq: u64,
        kind: &'static str,
        id: &str,
        severity: Option<&str>,
        rule: Option<&str>,
    ) -> BlueNotification {
        let payload = BluePayload {
            id: id.into(),
            severity: severity.map(Into::into),
            rule_id: rule.map(Into::into),
            ..BluePayload::default()
        };
        BlueNotification { seq, kind, payload }
    }

    #[test]
    fn groups_by_identity_and_kind_and_keeps_the_last_known_severity() {
        let groups = group_blue_timeline(&[
            notice(5, "assessment", "incident-a", None, None),
            notice(4, "coverage_restored", "collector", None, None),
            notice(
                1,
                "detected",
                "incident-a",
                Some("high"),
                Some("policy-drift"),
            ),
            notice(3, "watch_alert", "incident-b", Some("low"), None),
            notice(2, "coverage_gap", "collector", None, None),
            notice(6, "watch_error", "incident-a", None, None),
        ]);
        let shape: Vec<_> = groups
            .iter()
            .map(|group| {
                (
                    group.id.as_str(),
                    group.kind,
                    group.entries.iter().map(|entry| entry.seq).collect(),
                )
            })
            .collect();
        let expected: Vec<(&str, GroupKind, Vec<u64>)> = vec![
            ("incident-a", GroupKind::Watch, vec![6]),
            ("incident-a", GroupKind::Incident, vec![1, 5]),
            ("collector", GroupKind::Coverage, vec![2, 4]),
            ("incident-b", GroupKind::Incident, vec![3]),
        ];
        assert_eq!(shape, expected);
        assert_eq!(
            (groups[1].severity.as_deref(), groups[1].rule.as_deref()),
            (Some("high"), Some("policy-drift"))
        );
        let labels: Vec<_> = groups.iter().map(TimelineGroup::label).collect();
        assert_eq!(
            labels,
            [
                "Watch · AI watch failed",
                "HIGH · policy-drift",
                "Coverage · coverage restored",
                "LOW · watch alert"
            ]
        );
    }
}
