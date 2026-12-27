//! The event contract of the defensive agent: normalized events, event stores
//! and coverage adapters.
//!
//! Ports `decepticon_core/types/{ocsf_event,event_store}.py` and
//! `decepticon_core/protocols/{event_store,coverage}.py`. Like in Python, this is
//! only the contract: no store or adapter ships with it.

pub mod ocsf;
pub mod store;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};

use ocsf::{OcsfEvent, SignalType};

/// Turns the records of one log or telemetry source into [`OcsfEvent`]s.
pub trait CoverageAdapter: Send + Sync {
    /// The stable id that events carry as `source`.
    fn source_id(&self) -> &str;

    fn signal_type(&self) -> SignalType;

    /// Whether this adapter knows the record and should normalize it.
    fn claims(&self, raw: &Map<String, Value>) -> bool;

    /// Maps a claimed record to an event and keeps the original in `raw_data`.
    fn normalize(&self, raw: &Map<String, Value>) -> Result<OcsfEvent, Fail>;

    /// The ATT&CK techniques this source gives visibility into, if any. Tells
    /// "no evidence" from "no visibility".
    fn coverage_manifest(&self) -> Vec<String>;
}

#[cfg(test)]
mod tests;
