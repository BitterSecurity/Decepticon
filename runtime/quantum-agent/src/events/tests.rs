//! Replays `packages/decepticon/tests/unit/core/test_rust_document_parity.py` and
//! ports the cases of `decepticon-core/tests/test_event_store_contract.py`.

use std::sync::Mutex;

use indexmap::IndexMap;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::Fail;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::CoverageAdapter;
use super::ocsf::{OcsfEvent, SignalType};
use super::store::*;
use crate::pydantic::{Field, validate};
use crate::python_tool::parity::assert_units;

const FIXTURE: &str = include_str!("../../fixtures/parity-units/ocsf_events.json");

fn dump<T: Field + Serialize>(value: &Value) -> Value {
    match validate::<T>(value) {
        Ok(model) => json!({"returns": model}),
        Err(_) => json!({"returns": "<ValidationError>"}),
    }
}

fn promoted(value: &Value) -> Value {
    let event: OcsfEvent = validate(value).unwrap();
    json!({"returns": event.promoted()})
}

#[test]
fn events_match_recorded_python_results() {
    assert_units(FIXTURE, |name, value| match name {
        "OcsfEvent" => dump::<OcsfEvent>(value),
        "promoted" => promoted(value),
        "IngestResult" => dump::<IngestResult>(value),
        "EventPage" => dump::<EventPage>(value),
        "SourceInfo" => dump::<SourceInfo>(value),
        "StoreMetrics" => dump::<StoreMetrics>(value),
        "searchable" => json!({"returns": SEARCHABLE_FIELDS}),
        other => panic!("no unit {other}"),
    });
}

/// Just enough of a store to use the contract.
#[derive(Default)]
struct MemoryStore(Mutex<Vec<OcsfEvent>>);

impl MemoryStore {
    fn newest(&self, limit: usize, wanted: impl Fn(&OcsfEvent) -> bool) -> EventPage {
        let rows = self.0.lock().unwrap();
        let events: Vec<_> = rows
            .iter()
            .rev()
            .filter(|row| wanted(row))
            .cloned()
            .collect();
        let events: Vec<_> = events.into_iter().take(limit).collect();
        EventPage {
            next_cursor: events.last().and_then(|row| row.seq),
            events,
            has_more: false,
        }
    }

    fn per_source(&self) -> IndexMap<String, i64> {
        let mut sources = IndexMap::new();
        for row in self.0.lock().unwrap().iter() {
            *sources.entry(row.source.clone()).or_default() += 1;
        }
        sources
    }
}

impl EventStore for MemoryStore {
    fn append<'a>(&'a self, events: &'a [OcsfEvent]) -> Fut<'a, Result<IngestResult, Fail>> {
        Box::pin(async move {
            let (mut rows, mut accepted) = (self.0.lock().unwrap(), 0);
            for event in events {
                if rows.iter().any(|row| row.event_id == event.event_id) {
                    continue;
                }
                let seq = Some(rows.len() as i64 + 1);
                rows.push(OcsfEvent {
                    seq,
                    ..event.clone()
                });
                accepted += 1;
            }
            let rejected = events.len() as u64 - accepted;
            Ok(IngestResult { accepted, rejected })
        })
    }

    fn latest_seq(&self) -> Fut<'_, Result<i64, Fail>> {
        Box::pin(async { Ok(self.0.lock().unwrap().len() as i64) })
    }

    fn page(&self, after: i64, limit: usize) -> Fut<'_, Result<EventPage, Fail>> {
        Box::pin(async move {
            let rows = self.0.lock().unwrap();
            let events = rows.iter().skip(after as usize).take(limit).cloned();
            let events: Vec<_> = events.collect();
            Ok(EventPage {
                next_cursor: events.last().and_then(|row| row.seq),
                has_more: events.len() == limit,
                events,
            })
        })
    }

    fn search<'a>(
        &'a self,
        field: &'a str,
        value: &'a str,
        limit: usize,
        before: Option<i64>,
    ) -> Fut<'a, Result<EventPage, Fail>> {
        Box::pin(async move {
            Ok(self.newest(limit, |row| {
                before.is_none_or(|before| row.seq < Some(before))
                    && row.promoted().contains(&(field_name(field), json!(value)))
            }))
        })
    }

    fn timeline<'a>(
        &'a self,
        _start_at: &'a str,
        _end_at: &'a str,
        source: Option<&'a str>,
        limit: usize,
        _before: Option<i64>,
    ) -> Fut<'a, Result<EventPage, Fail>> {
        let wanted = move |row: &OcsfEvent| source.is_none_or(|source| row.source == source);
        Box::pin(async move { Ok(self.newest(limit, wanted)) })
    }

    fn sources(&self, limit: usize) -> Fut<'_, Result<Vec<SourceInfo>, Fail>> {
        let counts = self.per_source().into_iter().take(limit);
        let info = |(source, count)| {
            validate(&json!({"source": source, "events_retained": count})).unwrap()
        };
        let sources = counts.map(info).collect();
        Box::pin(async { Ok(sources) })
    }

    fn metrics(&self) -> Fut<'_, Result<StoreMetrics, Fail>> {
        let total = self.0.lock().unwrap().len();
        let counters = json!({"events_total": total, "per_source": self.per_source()});
        Box::pin(async move { validate(&counters) })
    }
}

fn field_name(field: &str) -> &'static str {
    let known = SEARCHABLE_FIELDS.into_iter().find(|name| *name == field);
    known.expect("an indexed field")
}

fn event(id: &str, source: &str, src_ip: Option<&str>) -> OcsfEvent {
    let value = json!({"event_id": id, "event_type": "t", "source": source, "src_ip": src_ip});
    validate(&value).unwrap()
}

fn ids(page: &EventPage) -> Vec<&str> {
    page.events
        .iter()
        .map(|event| event.event_id.as_str())
        .collect()
}

#[tokio::test]
async fn append_drops_known_events_and_pages_forward() {
    let store: Box<dyn EventStore> = Box::new(MemoryStore::default());
    let first = [event("a", "proxy", None), event("b", "proxy", None)];
    let stored = store.append(&first).await.unwrap();
    assert_eq!((stored.accepted, stored.rejected), (2, 0));
    let again = [event("a", "proxy", None), event("c", "proxy", None)];
    let stored = store.append(&again).await.unwrap();
    assert_eq!((stored.accepted, stored.rejected), (1, 1));
    assert_eq!(store.latest_seq().await.unwrap(), 3);
    let page = store.page(0, 2).await.unwrap();
    assert_eq!((ids(&page), page.next_cursor), (vec!["a", "b"], Some(2)));
    let page = store.page(2, 2).await.unwrap();
    assert_eq!((ids(&page), page.has_more), (vec!["c"], false));
}

#[tokio::test]
async fn queries_do_not_depend_on_the_source() {
    let store: Box<dyn EventStore> = Box::new(MemoryStore::default());
    let events = [
        event("1", "wazuh", Some("10.0.0.9")),
        event("2", "blue-ingress-proxy", Some("10.0.0.9")),
        event("3", "wazuh", Some("192.168.0.1")),
    ];
    store.append(&events).await.unwrap();
    let hits = store.search("src_ip", "10.0.0.9", 10, None).await.unwrap();
    assert_eq!(ids(&hits), ["2", "1"]);
    let older = store.search("src_ip", "10.0.0.9", 10, Some(2)).await;
    assert_eq!(ids(&older.unwrap()), ["1"]);
    let wazuh = store.timeline("", "", Some("wazuh"), TIMELINE_LIMIT, None);
    assert_eq!(ids(&wazuh.await.unwrap()), ["3", "1"]);
    let sources = store.sources(10).await.unwrap();
    let counts: Vec<_> = sources
        .iter()
        .map(|source| (source.source.as_str(), source.events_retained))
        .collect();
    assert_eq!(counts, [("wazuh", 2), ("blue-ingress-proxy", 1)]);
    let metrics = store.metrics().await.unwrap();
    assert_eq!((metrics.events_total, metrics.per_source["wazuh"]), (3, 2));
}

struct Passthrough;

impl CoverageAdapter for Passthrough {
    fn source_id(&self) -> &str {
        "syslog"
    }

    fn signal_type(&self) -> SignalType {
        SignalType::Log
    }

    fn claims(&self, raw: &Map<String, Value>) -> bool {
        raw.contains_key("line")
    }

    fn normalize(&self, raw: &Map<String, Value>) -> Result<OcsfEvent, Fail> {
        validate(&json!({
            "event_id": "1",
            "event_type": "line",
            "source": self.source_id(),
            "signal_type": self.signal_type(),
            "raw_data": raw["line"],
        }))
    }

    fn coverage_manifest(&self) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn an_adapter_keeps_the_original_record() {
    let adapter: &dyn CoverageAdapter = &Passthrough;
    let raw = json!({"line": "sshd: accepted"});
    let raw = raw.as_object().unwrap();
    assert!(adapter.claims(raw) && !adapter.claims(&Map::new()));
    let event = adapter.normalize(raw).unwrap();
    assert_eq!(event.raw_data.as_deref(), Some("sshd: accepted"));
    assert_eq!(
        (event.source.as_str(), event.signal_type),
        ("syslog", SignalType::Log)
    );
    assert!(adapter.coverage_manifest().is_empty());
}
