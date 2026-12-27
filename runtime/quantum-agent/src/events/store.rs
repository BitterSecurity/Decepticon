//! The query contract that every event store answers, whatever its backend.

use indexmap::IndexMap;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::Fail;

use super::ocsf::OcsfEvent;
use crate::pydantic::model;

/// The fields that every store finds by exact match. A store may index more.
pub const SEARCHABLE_FIELDS: [&str; 8] = [
    "source",
    "request_id",
    "trace_id",
    "span_id",
    "actor_user",
    "src_ip",
    "dst_ip",
    "device_host",
];

/// How many events [`EventStore::timeline`] gives when the caller does not say.
pub const TIMELINE_LIMIT: usize = 50;

model! {
    /// How many events of a batch were stored.
    IngestResult {
        accepted: u64,
        rejected: u64 = 0,
    }

    /// A page of events. `next_cursor` continues it; `None` means no more.
    EventPage {
        events: Vec<OcsfEvent> = Vec::new(),
        next_cursor: Option<i64> = None,
        has_more: bool = false,
    }

    /// A source that has delivered events.
    SourceInfo {
        source: String,
        signal_type: Option<String> = None,
        events_retained: u64 = 0,
        latest_seq: Option<i64> = None,
        last_received_at: Option<String> = None,
    }

    /// Counters of the whole store. Rejected events are a gap in the evidence.
    StoreMetrics {
        events_total: u64 = 0,
        latest_seq: u64 = 0,
        oldest_seq: u64 = 0,
        events_ingested_total: u64 = 0,
        events_evicted_total: u64 = 0,
        rejected_total: u64 = 0,
        per_source: IndexMap<String, i64> = IndexMap::new(),
    }
}

/// A store of normalized events.
///
/// Reads page by store sequence, so that events arriving meanwhile are neither
/// skipped nor read twice.
pub trait EventStore: Send + Sync {
    /// Stores a batch and drops events whose `event_id` is already there.
    fn append<'a>(&'a self, events: &'a [OcsfEvent]) -> Fut<'a, Result<IngestResult, Fail>>;

    /// The highest sequence given so far, or 0.
    fn latest_seq(&self) -> Fut<'_, Result<i64, Fail>>;

    /// Events after the sequence `after`, oldest first.
    fn page(&self, after: i64, limit: usize) -> Fut<'_, Result<EventPage, Fail>>;

    /// Events before `before` whose indexed `field` equals `value`, newest first.
    fn search<'a>(
        &'a self,
        field: &'a str,
        value: &'a str,
        limit: usize,
        before: Option<i64>,
    ) -> Fut<'a, Result<EventPage, Fail>>;

    /// Events received in a window of time, newest first.
    fn timeline<'a>(
        &'a self,
        start_at: &'a str,
        end_at: &'a str,
        source: Option<&'a str>,
        limit: usize,
        before: Option<i64>,
    ) -> Fut<'a, Result<EventPage, Fail>>;

    /// The sources that have delivered events.
    fn sources(&self, limit: usize) -> Fut<'_, Result<Vec<SourceInfo>, Fail>>;

    fn metrics(&self) -> Fut<'_, Result<StoreMetrics, Fail>>;
}
