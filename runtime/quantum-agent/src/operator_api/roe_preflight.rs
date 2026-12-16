//! Read-only preflight for a proposed local execution RoE.

use std::collections::HashSet;

use axum::{Json, body::Bytes, http::StatusCode};
use chrono::{DateTime, NaiveDate, NaiveTime};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{MAX_ROE_BYTES, RoeError, invalid_roe, parse_operator_roe};
use crate::engagement::scope::normalize_scope;
use crate::sandbox::roe::{PolicyOptions, compile_openshell_policy};

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum RoeDocumentKind {
    DirectMachine,
    ReviewedOperator,
}

#[derive(Serialize)]
pub(super) struct RoePreflight {
    sha256: String,
    engagement_name: String,
    document_kind: RoeDocumentKind,
    policy_sha256: String,
    in_scope: Vec<String>,
    out_of_scope: Vec<String>,
    authorized_window_count: usize,
}

pub(crate) struct ReviewedPreflight {
    pub sha256: String,
    pub policy_sha256: String,
}

/// The desktop approval path accepts only full reviewed RoE documents.
/// Legacy direct-machine documents remain valid only for the read-only API.
pub(crate) async fn preflight_reviewed(
    body: &[u8],
    expected_slug: &str,
) -> Result<ReviewedPreflight, String> {
    let Json(result) = preflight_roe(Bytes::copy_from_slice(body))
        .await
        .map_err(|(_, Json(error))| error.detail)?;
    if !matches!(result.document_kind, RoeDocumentKind::ReviewedOperator)
        || result.engagement_name != expected_slug
    {
        return Err("reviewed RoE must match the selected work".into());
    }
    let document: Value = serde_json::from_slice(body).map_err(|_| "invalid reviewed RoE")?;
    let start = document["start_date"]
        .as_str()
        .and_then(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        .ok_or("invalid reviewed start date")?;
    let end = document["end_date"]
        .as_str()
        .and_then(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        .ok_or("invalid reviewed end date")?;
    let windows = document["machine_enforcement"]["authorized_windows"]
        .as_array()
        .ok_or("missing authorized windows")?;
    for window in windows {
        let pair = window.as_array().filter(|pair| pair.len() == 2);
        let bounds = pair.map_or_else(
            || (window.get("start"), window.get("end")),
            |pair| (pair.first(), pair.get(1)),
        );
        let parse = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        };
        let (Some(window_start), Some(window_end)) = (parse(bounds.0), parse(bounds.1)) else {
            return Err("invalid authorized window".into());
        };
        let exclusive_next_midnight = end.succ_opt().is_some_and(|next| {
            window_end.date_naive() == next && window_end.time() == NaiveTime::MIN
        });
        if window_start.date_naive() < start
            || (window_end.date_naive() > end && !exclusive_next_midnight)
        {
            return Err("authorized window falls outside reviewed dates".into());
        }
    }
    Ok(ReviewedPreflight {
        sha256: result.sha256,
        policy_sha256: result.policy_sha256,
    })
}

#[cfg(test)]
mod desktop_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn desktop_rejects_legacy_direct_machine_and_wrong_work() {
        let direct = include_bytes!(
            "../../../../packages/decepticon-core/tests/testdata/go-direct-roe.json"
        );
        assert!(preflight_reviewed(direct, "work-123").await.is_err());
        let mut reviewed: Value = serde_json::from_slice(direct).unwrap();
        reviewed["client"] = json!("Synthetic local operator");
        reviewed["start_date"] = json!("2026-12-15");
        reviewed["end_date"] = json!("2026-12-22");
        reviewed["engagement_type"] = json!("external");
        reviewed["testing_window"] = json!("UTC window in machine_enforcement");
        reviewed["authorization_reference"] = json!("Synthetic authorization fixture");
        reviewed["in_scope"] = json!([{"target":"example.test","type":"domain"}, {"target":"https://app.example.test/path","type":"application"}]);
        reviewed["out_of_scope"] = json!([{"target":"admin.example.test","type":"domain"}]);
        let bytes = serde_json::to_vec(&reviewed).unwrap();
        assert!(preflight_reviewed(&bytes, "work-other").await.is_err());
        assert!(preflight_reviewed(&bytes, "work-123").await.is_ok());
        reviewed["end_date"] = json!("2026-12-21");
        assert!(
            preflight_reviewed(&serde_json::to_vec(&reviewed).unwrap(), "work-123")
                .await
                .is_ok()
        );
        reviewed["start_date"] = json!("2026-12-16");
        assert!(
            preflight_reviewed(&serde_json::to_vec(&reviewed).unwrap(), "work-123")
                .await
                .is_err()
        );
        reviewed["start_date"] = json!("2026-12-15");
        reviewed["end_date"] = json!("2026-12-15");
        reviewed["machine_enforcement"]["authorized_windows"] =
            json!([["2026-12-15T09:00:00-08:00", "2026-12-15T17:00:00-08:00"]]);
        assert!(
            preflight_reviewed(&serde_json::to_vec(&reviewed).unwrap(), "work-123")
                .await
                .is_ok()
        );
    }
}

fn valid_engagement_name(name: &str) -> bool {
    name.len() <= 128
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn machine_targets(
    machine: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, RoeError> {
    let Some(value) = machine.get(key) else {
        return if key == "in_scope" {
            Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                "machine_enforcement.in_scope is required.",
            ))
        } else {
            Ok(Vec::new())
        };
    };
    let items = value.as_array().ok_or_else(|| {
        invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("machine_enforcement.{key} must be an array."),
        )
    })?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|target| !target.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    invalid_roe(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        format!("machine_enforcement.{key} must contain nonempty strings."),
                    )
                })
        })
        .collect()
}

fn window_count(
    machine: &serde_json::Map<String, Value>,
    key: &str,
    required: bool,
) -> Result<usize, RoeError> {
    let Some(value) = machine.get(key) else {
        return if required {
            Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("machine_enforcement.{key} is required."),
            ))
        } else {
            Ok(0)
        };
    };
    let items = value.as_array().ok_or_else(|| {
        invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("machine_enforcement.{key} must be an array."),
        )
    })?;
    if required && items.is_empty() {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("machine_enforcement.{key} cannot be empty."),
        ));
    }
    for item in items {
        let pair = item.as_array().filter(|pair| pair.len() == 2);
        let (start, end) = pair.map_or_else(
            || (item.get("start"), item.get("end")),
            |pair| (pair.first(), pair.get(1)),
        );
        let parse = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        };
        let (Some(start), Some(end)) = (parse(start), parse(end)) else {
            return Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("machine_enforcement.{key} contains an invalid interval."),
            ));
        };
        if end <= start {
            return Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("machine_enforcement.{key} contains a nonpositive interval."),
            ));
        }
    }
    Ok(items.len())
}

pub(super) async fn preflight_roe(body: Bytes) -> Result<Json<RoePreflight>, RoeError> {
    if body.len() > MAX_ROE_BYTES {
        return Err(invalid_roe(
            StatusCode::PAYLOAD_TOO_LARGE,
            "RoE exceeds the 1 MiB document limit.",
        ));
    }
    let document: Value = serde_json::from_slice(&body)
        .map_err(|_| invalid_roe(StatusCode::UNPROCESSABLE_ENTITY, "Invalid RoE document."))?;
    let root = document.as_object().ok_or_else(|| {
        invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE must be a JSON object.",
        )
    })?;
    let direct = root.len() == 2
        && root.contains_key("engagement_name")
        && root.contains_key("machine_enforcement");
    let (name, human, document_kind) = if direct {
        let name = root
            .get("engagement_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        (name, None, RoeDocumentKind::DirectMachine)
    } else {
        let operator = parse_operator_roe(&body)?;
        let start = NaiveDate::parse_from_str(&operator.start_date, "%Y-%m-%d");
        let end = NaiveDate::parse_from_str(&operator.end_date, "%Y-%m-%d");
        if operator.client.trim().is_empty()
            || operator.testing_window.trim().is_empty()
            || operator
                .out_of_scope
                .iter()
                .any(|entry| entry.target.trim().is_empty())
            || !matches!((&start, &end), (Ok(start), Ok(end)) if start <= end)
        {
            return Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Reviewed RoE requires a client, testing window, valid ordered dates and nonempty exclusions.",
            ));
        }
        let human_in: Vec<String> = operator
            .in_scope
            .into_iter()
            .map(|entry| entry.target)
            .collect();
        let human_out: Vec<String> = operator
            .out_of_scope
            .into_iter()
            .map(|entry| entry.target)
            .collect();
        (
            operator.engagement_name,
            Some((human_in, human_out)),
            RoeDocumentKind::ReviewedOperator,
        )
    };
    if !valid_engagement_name(&name) {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE engagement_name must be a valid workspace slug.",
        ));
    }
    let machine = root
        .get("machine_enforcement")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                "RoE requires a machine_enforcement object.",
            )
        })?;
    const ALLOWED: &[&str] = &[
        "in_scope",
        "out_of_scope",
        "authorized_windows",
        "blackout_windows",
        "forbidden_destinations",
        "allow_cloud_metadata",
        "allow_sensitive_tlds",
    ];
    if machine.keys().any(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "machine_enforcement contains an unsupported field.",
        ));
    }
    for key in ["allow_cloud_metadata", "allow_sensitive_tlds"] {
        if machine.get(key).is_some_and(|value| !value.is_boolean()) {
            return Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("machine_enforcement.{key} must be a boolean."),
            ));
        }
    }
    if machine.get("forbidden_destinations").is_some_and(|value| {
        !value.as_array().is_some_and(|items| {
            items
                .iter()
                .all(|item| item.as_str().is_some_and(|value| !value.trim().is_empty()))
        })
    }) {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "machine_enforcement.forbidden_destinations must be an array of nonempty strings.",
        ));
    }
    let in_scope = machine_targets(machine, "in_scope")?;
    let out_of_scope = machine_targets(machine, "out_of_scope")?;
    let normalized = normalize_scope(&in_scope, &out_of_scope)
        .map_err(|detail| invalid_roe(StatusCode::UNPROCESSABLE_ENTITY, detail))?;
    if !normalized.dropped.is_empty() {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "machine_enforcement contains a target that cannot be enforced.",
        ));
    }
    if let Some((human_in, human_out)) = human {
        let human_scope = normalize_scope(&human_in, &human_out)
            .map_err(|detail| invalid_roe(StatusCode::UNPROCESSABLE_ENTITY, detail))?;
        if !human_scope.dropped.is_empty()
            || normalized.in_scope.iter().collect::<HashSet<_>>()
                != human_scope.in_scope.iter().collect()
            || normalized.out_of_scope.iter().collect::<HashSet<_>>()
                != human_scope.out_of_scope.iter().collect()
        {
            return Err(invalid_roe(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Reviewed and machine scopes differ after normalization.",
            ));
        }
    }
    let authorized_window_count = window_count(machine, "authorized_windows", true)?;
    window_count(machine, "blackout_windows", false)?;
    let options = PolicyOptions::from_environment().map_err(|_| {
        invalid_roe(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Local OpenShell policy configuration is invalid.",
        )
    })?;
    let compiled = compile_openshell_policy(&document["machine_enforcement"], &options);
    if !compiled.errors.is_empty() || !compiled.warnings.is_empty() {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            compiled
                .errors
                .into_iter()
                .chain(compiled.warnings)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    Ok(Json(RoePreflight {
        sha256: format!("{:x}", Sha256::digest(&body)),
        engagement_name: name,
        document_kind,
        policy_sha256: compiled.canonical_hash,
        in_scope: normalized.in_scope,
        out_of_scope: normalized.out_of_scope,
        authorized_window_count,
    }))
}
