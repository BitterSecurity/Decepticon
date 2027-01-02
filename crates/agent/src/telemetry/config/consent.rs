//! Pure environment preference and legacy consent parsing.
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

/// Preserve the existing explicit-choice API: an absent choice resolves off.
pub fn resolve_mode(env: &HashMap<String, String>) -> TelemetryMode {
    if truthy(env.get("DO_NOT_TRACK").map(String::as_str)) {
        return TelemetryMode::Off;
    }
    TelemetryMode::parse(
        env.get("DECEPTICON_TELEMETRY")
            .map(String::as_str)
            .unwrap_or("off"),
    )
    .unwrap_or(TelemetryMode::Off)
}

/// None defers to a saved choice. Unknown nonblank values explicitly turn off.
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
