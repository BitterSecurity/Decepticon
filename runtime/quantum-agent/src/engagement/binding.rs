//! Restrict a launcher-bound runtime to its approved engagement.

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value};

fn invalid(message: &'static str) -> Fail {
    Fail::Py("ValueError", message.into())
}

pub(super) fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

pub(super) fn assert_runtime_binding(
    state: &Map<String, Value>,
    config: &Map<String, Value>,
) -> Result<(), Fail> {
    let active = std::env::var("DECEPTICON_RUNTIME_ENGAGEMENT").unwrap_or_default();
    assert_binding(state, config, &active)
}

fn assert_binding(
    state: &Map<String, Value>,
    config: &Map<String, Value>,
    active: &str,
) -> Result<(), Fail> {
    if active.is_empty() {
        return Ok(());
    }
    if !valid_label(active) {
        return Err(invalid("Invalid launcher runtime engagement"));
    }
    let state_name = field(state, "engagement_name");
    let config_name = field(config, "engagement_name");
    if state_name.or(config_name) != Some(active)
        || state_name.is_some_and(|value| value != active)
        || config_name.is_some_and(|value| value != active)
    {
        return Err(invalid(
            "Session does not belong to the launcher runtime engagement",
        ));
    }
    if [state, config]
        .into_iter()
        .filter_map(|source| field(source, "kg_engagement"))
        .any(|value| value != active)
    {
        return Err(invalid(
            "KG engagement does not belong to the launcher runtime engagement",
        ));
    }
    let active_path = format!("/workspace/{active}");
    for source in [state, config] {
        if let Some(path) = field(source, "workspace_path")
            && path != "/workspace"
            && path != active_path
        {
            return Err(invalid(
                "Session does not belong to the launcher runtime workspace",
            ));
        }
    }
    if let (Some(state_path), Some(config_path)) = (
        field(state, "workspace_path"),
        field(config, "workspace_path"),
    ) && state_path != config_path
    {
        return Err(invalid("Checkpoint and run workspace mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_format_matches_python_contract() {
        assert!(valid_label("eng-1.alpha"));
        assert!(valid_label(&"a".repeat(128)));
        for label in ["", "-wrong", "../sibling", "école", "a b", &"a".repeat(129)] {
            assert!(!valid_label(label), "{label}");
        }
    }

    #[test]
    fn launcher_binding_rejects_stale_or_foreign_context() {
        let state =
            serde_json::json!({"engagement_name":"owned-case", "workspace_path":"/workspace"});
        let config =
            serde_json::json!({"engagement_name":"owned-case", "workspace_path":"/workspace"});
        assert!(
            assert_binding(
                state.as_object().unwrap(),
                config.as_object().unwrap(),
                "owned-case"
            )
            .is_ok()
        );
        let matching_kg = serde_json::json!({
            "engagement_name":"owned-case",
            "kg_engagement":"owned-case",
            "workspace_path":"/workspace"
        });
        assert!(
            assert_binding(
                matching_kg.as_object().unwrap(),
                config.as_object().unwrap(),
                "owned-case"
            )
            .is_ok()
        );
        for (state, config) in [
            (
                serde_json::json!({"engagement_name":"owned-case", "kg_engagement":"sibling"}),
                serde_json::json!({"engagement_name":"owned-case"}),
            ),
            (
                serde_json::json!({"engagement_name":"owned-case"}),
                serde_json::json!({"engagement_name":"owned-case", "kg_engagement":"sibling"}),
            ),
            (
                serde_json::json!({"engagement_name":"sibling"}),
                serde_json::json!({"engagement_name":"owned-case"}),
            ),
            (
                serde_json::json!({"engagement_name":"owned-case"}),
                serde_json::json!({"engagement_name":"sibling"}),
            ),
            (
                serde_json::json!({"engagement_name":"owned-case", "workspace_path":"/workspace/sibling"}),
                serde_json::json!({}),
            ),
            (
                serde_json::json!({"engagement_name":"owned-case", "workspace_path":"/workspace"}),
                serde_json::json!({"workspace_path":"/workspace/owned-case"}),
            ),
            (serde_json::json!({}), serde_json::json!({})),
        ] {
            assert!(
                assert_binding(
                    state.as_object().unwrap(),
                    config.as_object().unwrap(),
                    "owned-case"
                )
                .is_err()
            );
        }
    }
}
