//! Validation of monitor pages. Only allowlisted, bounded fields are kept.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::error::Result;
use crate::schema::{Issues, Path, at};
use crate::utils::blue_text::blue_display_text;

pub const PAGE_LIMIT: usize = 100;
const KINDS: [&str; 7] = [
    "detected",
    "assessment",
    "analysis_error",
    "watch_alert",
    "watch_error",
    "coverage_gap",
    "coverage_restored",
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlueEvidence {
    pub method: Option<String>,
    pub uri: Option<String>,
    pub status: Option<f64>,
    pub message_excerpt: Option<String>,
    pub event_seqs: Option<Vec<f64>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BluePayload {
    pub id: String,
    pub rule_id: Option<String>,
    pub severity: Option<String>,
    pub analysis: Option<String>,
    pub start_seq: Option<f64>,
    pub end_seq: Option<f64>,
    pub error: Option<String>,
    pub reason: Option<String>,
    /// JSON text of the revision; a number and a string differ.
    pub revision: Option<String>,
    pub counters: Option<IndexMap<String, f64>>,
    pub evidence: Option<BlueEvidence>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlueNotification {
    pub seq: u64,
    pub kind: &'static str,
    pub payload: BluePayload,
}

#[derive(Debug)]
pub struct Page {
    pub notifications: Vec<BlueNotification>,
    pub next_after: Option<u64>,
    pub latest_seq: Option<u64>,
    pub has_more: bool,
}

/// Reads optional members of one object, recording issues.
struct Fields<'a, 'i> {
    map: &'a Map<String, Value>,
    path: Path,
    issues: &'i mut Issues,
}

impl<'a> Fields<'a, '_> {
    fn optional<T>(
        &mut self,
        name: &str,
        read: impl FnOnce(&mut Issues, Option<&'a Value>, &[Value]) -> Option<T>,
    ) -> Option<T> {
        let value = self.map.get(name)?;
        read(self.issues, Some(value), &at(&self.path, name))
    }

    fn display(&mut self, name: &str, max: usize) -> Option<String> {
        self.optional(name, Issues::string)
            .map(|text| blue_display_text(text, max))
    }

    fn number(&mut self, name: &str) -> Option<f64> {
        self.optional(name, Issues::number)
    }
}

pub fn parse_page(value: &Value) -> Result<Page> {
    let mut issues = Issues::default();
    let page = read_page(value, &mut issues);
    issues.finish(page)
}

fn read_page(value: &Value, issues: &mut Issues) -> Option<Page> {
    let map = issues.object(Some(value), &[])?;
    let path = vec![Value::from("notifications")];
    let notifications = issues
        .array(map.get("notifications"), Some(PAGE_LIMIT), &path)
        .map(|items| {
            let read = |(index, item)| read_notification(item, &at(&path, index), issues);
            items.iter().enumerate().map(read).collect::<Vec<_>>()
        });
    let mut fields = Fields {
        map,
        path: Vec::new(),
        issues,
    };
    let next_after = fields.optional("next_after", Issues::count);
    let latest_seq = fields.optional("latest_seq", Issues::count);
    let has_more = issues.boolean(map.get("has_more"), &["has_more".into()]);
    Some(Page {
        notifications: notifications?.into_iter().collect::<Option<_>>()?,
        next_after,
        latest_seq,
        has_more: has_more?,
    })
}

fn read_notification(
    value: &Value,
    path: &[Value],
    issues: &mut Issues,
) -> Option<BlueNotification> {
    let map = issues.object(Some(value), path)?;
    let seq = issues.count(map.get("seq"), &at(path, "seq"));
    let kind = issues.choice(map.get("kind"), &KINDS, &at(path, "kind"));
    let payload_path = at(path, "payload");
    let payload = issues.object(map.get("payload"), &payload_path);
    let payload = payload.and_then(|map| {
        read_payload(Fields {
            map,
            path: payload_path,
            issues,
        })
    });
    Some(BlueNotification {
        seq: seq?,
        kind: kind?,
        payload: payload?,
    })
}

fn read_payload(mut fields: Fields) -> Option<BluePayload> {
    let id = fields
        .issues
        .string(fields.map.get("id"), &at(&fields.path, "id"))
        .map(String::from);
    let payload = BluePayload {
        rule_id: fields.display("rule_id", 80),
        severity: fields.display("severity", 24),
        analysis: fields.display("analysis", 600),
        start_seq: fields.number("start_seq"),
        end_seq: fields.number("end_seq"),
        error: fields.display("error", 220),
        reason: fields.display("reason", 80),
        revision: fields
            .optional("revision", Issues::text_or_number)
            .map(Value::to_string),
        counters: fields
            .optional("counters", Issues::number_record)
            .map(bound_counters),
        evidence: read_evidence(&mut fields),
        id: String::new(),
    };
    Some(BluePayload { id: id?, ..payload })
}

fn bound_counters(counters: Vec<(String, f64)>) -> IndexMap<String, f64> {
    counters
        .into_iter()
        .take(8)
        .map(|(name, count)| (blue_display_text(&name, 64), count))
        .collect()
}

fn read_evidence(parent: &mut Fields) -> Option<BlueEvidence> {
    let map = parent.optional("evidence", Issues::object)?;
    let path = at(&parent.path, "evidence");
    let mut fields = Fields {
        map,
        path,
        issues: parent.issues,
    };
    Some(BlueEvidence {
        method: fields.display("method", 16),
        uri: fields
            .optional("uri", Issues::string)
            .map(|uri| blue_display_text(uri.split(['?', '#']).next().unwrap_or_default(), 160)),
        status: fields.number("status"),
        message_excerpt: fields.display("message_excerpt", 180),
        event_seqs: fields.optional("event_seqs", read_sequences),
    })
}

fn read_sequences(issues: &mut Issues, value: Option<&Value>, path: &[Value]) -> Option<Vec<f64>> {
    let items = issues.array(value, None, path)?;
    let numbers: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(index, item)| issues.number(Some(item), &at(path, index)))
        .collect();
    numbers.into_iter().take(9).collect()
}
