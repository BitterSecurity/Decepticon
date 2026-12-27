//! The normalized security event, a subset of the Open Cybersecurity Schema
//! Framework (OCSF).
//!
//! Class and category ids are open numbers: the coverage adapters map them.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::pydantic::{Field, Timestamp, choices, model};

/// The version of this envelope, which is not a claim of full OCSF compliance.
pub const SCHEMA_VERSION: i64 = 1;

/// The coarse kind of sensor that a source is.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalType {
    Http,
    Log,
    Process,
    Auth,
    Network,
    Dns,
    File,
    Audit,
    Cloud,
    Edr,
    Email,
    #[default]
    Other,
}

choices!(SignalType);

/// The OCSF `severity_id`. The source's own wording stays in `severity_text`.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum SeverityId {
    #[default]
    Unknown = 0,
    Informational = 1,
    Low = 2,
    Medium = 3,
    High = 4,
    Critical = 5,
    Fatal = 6,
    Other = 99,
}

impl Field for SeverityId {
    fn read(value: &Value) -> Result<Self, String> {
        Ok(match i64::read(value)? {
            0 => Self::Unknown,
            1 => Self::Informational,
            2 => Self::Low,
            3 => Self::Medium,
            4 => Self::High,
            5 => Self::Critical,
            6 => Self::Fatal,
            99 => Self::Other,
            _ => return Err("Input should be 0, 1, 2, 3, 4, 5, 6 or 99".into()),
        })
    }
}

impl Serialize for SeverityId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

model! {
    /// A value to pivot on, such as `src_endpoint.ip` with type `ip`.
    Observable {
        /// The dotted name of the field the value came from.
        name: String,
        r#type: String,
        value: String,
    }

    /// Where an event came from and how it was collected.
    Metadata {
        schema_version: i64 = SCHEMA_VERSION,
        product_name: Option<String> = None,
        vendor_name: Option<String> = None,
        source_id: Option<String> = None,
        sensor_file: Option<String> = None,
        sensor_offset: Option<i64> = None,
        /// The id the application gave, which is not the collector's `event_id`.
        source_event_id: Option<String> = None,
        /// The event's own time as received, before parsing.
        original_time: Option<String> = None,
        labels: IndexMap<String, String> = IndexMap::new(),
    }

    /// One normalized security event.
    OcsfEvent {
        /// Deterministic, so that a store can drop duplicates.
        event_id: String,
        event_type: String,
        signal_type: SignalType = SignalType::Other,
        source: String,
        class_uid: Option<i64> = None,
        category_uid: Option<i64> = None,
        activity_id: Option<i64> = None,
        type_uid: Option<i64> = None,
        /// When it happened.
        occurred_at: Option<Timestamp> = None,
        /// When it was collected.
        observed_at: Option<Timestamp> = None,
        severity_id: SeverityId = SeverityId::Unknown,
        severity_text: Option<String> = None,
        request_id: Option<String> = None,
        trace_id: Option<String> = None,
        span_id: Option<String> = None,
        actor_user: Option<String> = None,
        src_ip: Option<String> = None,
        dst_ip: Option<String> = None,
        device_host: Option<String> = None,
        message: Option<String> = None,
        observables: Vec<Observable> = Vec::new(),
        attributes: Map<String, Value> = Map::new(),
        metadata: Metadata = Metadata::default(),
        /// The original record, word for word.
        raw_data: Option<String> = None,
        /// Fields of the source that have no place in the schema.
        unmapped: Map<String, Value> = Map::new(),
        /// The position that the store gives the event.
        seq: Option<i64> = None,
    }
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            product_name: None,
            vendor_name: None,
            source_id: None,
            sensor_file: None,
            sensor_offset: None,
            source_event_id: None,
            original_time: None,
            labels: IndexMap::new(),
        }
    }
}

impl OcsfEvent {
    /// The query keys that a store keeps as typed columns, whatever the source.
    pub fn promoted(&self) -> [(&'static str, Value); 17] {
        let time = |time: Option<Timestamp>| json!(time.map(|time| time.isoformat()));
        [
            ("event_id", json!(self.event_id)),
            ("event_type", json!(self.event_type)),
            ("signal_type", json!(self.signal_type)),
            ("source", json!(self.source)),
            ("occurred_at", time(self.occurred_at)),
            ("observed_at", time(self.observed_at)),
            ("severity_id", json!(self.severity_id)),
            ("class_uid", json!(self.class_uid)),
            ("category_uid", json!(self.category_uid)),
            ("activity_id", json!(self.activity_id)),
            ("request_id", json!(self.request_id)),
            ("trace_id", json!(self.trace_id)),
            ("span_id", json!(self.span_id)),
            ("actor_user", json!(self.actor_user)),
            ("src_ip", json!(self.src_ip)),
            ("dst_ip", json!(self.dst_ip)),
            ("device_host", json!(self.device_host)),
        ]
    }
}
