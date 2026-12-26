use serde_json::Value;

use crate::js;

/// Usable machine targets for client readiness and display. Enforcement is the
/// runtime's; this is not a substitute for its RoE validation.
pub fn machine_scope_targets(roe: &Value) -> Vec<String> {
    let Some(entries) = roe.as_object().and_then(|roe| {
        roe.get("machine_enforcement")?
            .as_object()?
            .get("in_scope")?
            .as_array()
    }) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            entry
                .as_str()
                .or_else(|| entry.as_object()?.get("target")?.as_str())
        })
        .filter(|target| !js::trim(target).is_empty())
        .map(Into::into)
        .collect()
}
