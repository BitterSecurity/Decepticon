//! Environment policy and legacy consent parsing. No settings file access.
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TelemetryMode {
    Off,
    Basic,
}

impl TelemetryMode {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "basic" | "research" => Some(Self::Basic),
            _ => None,
        }
    }
}

fn truthy(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        ["1", "true", "yes", "on"].contains(&value.trim().to_ascii_lowercase().as_str())
    })
}

/// None defers to a saved choice. Unknown nonempty values are explicitly off.
pub(super) fn preference(env: &HashMap<String, String>) -> Option<TelemetryMode> {
    if ["DO_NOT_TRACK", "BENCHMARK_MODE"]
        .iter()
        .any(|key| truthy(env.get(*key).map(String::as_str)))
    {
        return Some(TelemetryMode::Off);
    }
    env.get("DECEPTICON_TELEMETRY")
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| TelemetryMode::parse(raw).unwrap_or(TelemetryMode::Off))
}
