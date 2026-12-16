//! Read-only operator contracts used by the local CLI and TUI.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::Arc};

use crate::agent::intake;

pub(crate) mod roe_preflight;

const MAX_ROE_BYTES: usize = 1_048_576;
// These are the two OSS bundles in the Python graph manifest. Their order is
// part of the CLI inventory response; enabled state comes from Quantum's
// actual registered graph IDs, never from the manifest or environment alone.
const STANDARD_GRAPHS: &[&str] = &[
    "decepticon",
    "recon",
    "autohunt",
    "soundwave",
    "exploit",
    "finding_verifier",
    "finding_reporter",
    "postexploit",
    "analyst",
    "reverser",
    "contract_auditor",
    "cloud_hunter",
    "ad_operator",
    "phisher",
    "mobile_operator",
    "wireless_operator",
    "osint_operator",
    "iot_operator",
    "ics_operator",
    "forensicator",
    "supply_chain_operator",
];
const PLUGIN_GRAPHS: &[&str] = &[
    "vulnresearch",
    "scanner",
    "detector",
    "verifier",
    "patcher",
    "exploiter",
];

#[derive(Clone, Serialize)]
struct BundleStatus {
    name: &'static str,
    enabled: bool,
    graphs: &'static [&'static str],
}

#[derive(Clone, Serialize)]
struct BundlesResponse {
    bundles: [BundleStatus; 2],
    toggle_supported: bool,
}

fn bundle_inventory(graph_ids: impl IntoIterator<Item = String>) -> BundlesResponse {
    let registered: HashSet<String> = graph_ids.into_iter().collect();
    BundlesResponse {
        toggle_supported: false,
        bundles: [
            BundleStatus {
                name: "standard",
                enabled: STANDARD_GRAPHS.iter().all(|id| registered.contains(*id)),
                graphs: STANDARD_GRAPHS,
            },
            BundleStatus {
                name: "plugins",
                enabled: PLUGIN_GRAPHS.iter().all(|id| registered.contains(*id)),
                graphs: PLUGIN_GRAPHS,
            },
        ],
    }
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Purpose {
    Execution,
    Planning,
    Observation,
    Intake,
}

#[derive(Serialize)]
struct RolePurpose {
    role: String,
    purpose: Purpose,
}

#[derive(Serialize)]
struct InvalidRole {
    detail: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum EngagementType {
    External,
    Internal,
    Hybrid,
    AssumedBreach,
    Physical,
}

#[derive(Deserialize)]
struct ScopeEntry {
    target: String,
    #[serde(rename = "type")]
    _kind: String,
    #[serde(default, rename = "notes")]
    _notes: String,
}

#[derive(Deserialize)]
struct EscalationContact {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "role")]
    _role: String,
    #[serde(rename = "channel")]
    _channel: String,
    #[serde(default, rename = "available")]
    _available: String,
}

fn deserialize_legacy_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Bool(value) => Ok(value),
        serde_json::Value::Number(value) => match value.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            _ => Err(D::Error::custom("invalid boolean")),
        },
        serde_json::Value::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
            "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
            _ => Err(D::Error::custom("invalid boolean")),
        },
        _ => Err(D::Error::custom("invalid boolean")),
    }
}

fn default_cleanup_required() -> bool {
    true
}

#[derive(Deserialize)]
struct OperatorRoe {
    engagement_name: String,
    client: String,
    start_date: String,
    end_date: String,
    #[serde(rename = "engagement_type")]
    _engagement_type: EngagementType,
    testing_window: String,
    #[serde(default)]
    in_scope: Vec<ScopeEntry>,
    #[serde(default)]
    out_of_scope: Vec<ScopeEntry>,
    #[serde(default, rename = "prohibited_actions")]
    _prohibited_actions: Vec<String>,
    #[serde(default, rename = "permitted_actions")]
    _permitted_actions: Vec<String>,
    #[serde(default, rename = "escalation_contacts")]
    _escalation_contacts: Vec<EscalationContact>,
    #[serde(default, rename = "incident_procedure")]
    _incident_procedure: String,
    #[serde(default)]
    authorization_reference: String,
    #[serde(default, rename = "data_handling")]
    _data_handling: String,
    #[serde(
        default = "default_cleanup_required",
        rename = "cleanup_required",
        deserialize_with = "deserialize_legacy_bool"
    )]
    _cleanup_required: bool,
    #[serde(default, rename = "version")]
    _version: String,
    #[serde(default, rename = "last_updated")]
    _last_updated: String,
}

#[derive(Serialize)]
struct RoeValidation {
    sha256: String,
    engagement_name: String,
}

#[derive(Serialize)]
struct InvalidRoe {
    detail: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalProtocol {
    schema_version: u32,
    runtime: &'static str,
    capabilities: [&'static str; 4],
}

pub fn routes(graph_ids: impl IntoIterator<Item = String>) -> Router {
    let inventory = Arc::new(bundle_inventory(graph_ids));
    Router::new()
        .route("/_decepticon/local/protocol", get(local_protocol))
        .route("/_decepticon/roles/{role}/purpose", get(role_purpose))
        .route(
            "/_decepticon/bundles",
            get(move || {
                let inventory = Arc::clone(&inventory);
                async move { Json((*inventory).clone()) }
            }),
        )
        .route(
            "/_decepticon/roe/validate",
            post(validate_roe).layer(DefaultBodyLimit::max(MAX_ROE_BYTES + 1)),
        )
        .route(
            "/_decepticon/roe/preflight",
            post(roe_preflight::preflight_roe).layer(DefaultBodyLimit::max(MAX_ROE_BYTES + 1)),
        )
}

async fn local_protocol() -> Json<LocalProtocol> {
    Json(LocalProtocol {
        schema_version: 1,
        runtime: "quantum-rust",
        capabilities: [
            "role-purpose",
            "roe-validate",
            "bundle-inventory",
            "roe-preflight",
        ],
    })
}

type RoeError = (StatusCode, Json<InvalidRoe>);

fn invalid_roe(status: StatusCode, detail: impl Into<String>) -> RoeError {
    (
        status,
        Json(InvalidRoe {
            detail: detail.into(),
        }),
    )
}

fn parse_operator_roe(body: &[u8]) -> Result<OperatorRoe, RoeError> {
    if body.len() > MAX_ROE_BYTES {
        return Err(invalid_roe(
            StatusCode::PAYLOAD_TOO_LARGE,
            "RoE exceeds the 1 MiB document limit.",
        ));
    }
    let roe: OperatorRoe = serde_json::from_slice(body)
        .map_err(|_| invalid_roe(StatusCode::UNPROCESSABLE_ENTITY, "Invalid RoE document."))?;
    if roe.engagement_name.trim().is_empty() || roe.authorization_reference.trim().is_empty() {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE requires a non-empty engagement_name and authorization_reference.",
        ));
    }
    if roe.in_scope.is_empty()
        || roe
            .in_scope
            .iter()
            .any(|entry| entry.target.trim().is_empty())
    {
        return Err(invalid_roe(
            StatusCode::UNPROCESSABLE_ENTITY,
            "RoE requires at least one non-empty in_scope target.",
        ));
    }
    Ok(roe)
}

async fn validate_roe(body: Bytes) -> Result<Json<RoeValidation>, RoeError> {
    let roe = parse_operator_roe(&body)?;
    Ok(Json(RoeValidation {
        sha256: format!("{:x}", Sha256::digest(&body)),
        engagement_name: roe.engagement_name,
    }))
}

async fn role_purpose(
    Path(role): Path<String>,
) -> Result<Json<RolePurpose>, (StatusCode, Json<InvalidRole>)> {
    if role.is_empty()
        || role.len() > 128
        || !role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(InvalidRole {
                detail: "Invalid role name",
            }),
        ));
    }
    let purpose = match role.as_str() {
        intake::GRAPH_ID => Purpose::Intake,
        "soundwave" => Purpose::Planning,
        "blue_cell" => Purpose::Observation,
        _ => Purpose::Execution,
    };
    Ok(Json(RolePurpose { role, purpose }))
}

#[cfg(test)]
mod intake_tests {
    use super::*;

    #[tokio::test]
    async fn intake_purpose_is_distinct_from_execution_and_plan() {
        let Json(purpose) = role_purpose(Path("decepticon_intake".into()))
            .await
            .ok()
            .expect("intake purpose");
        assert_eq!(
            serde_json::to_value(purpose).expect("purpose JSON"),
            serde_json::json!({"role": "decepticon_intake", "purpose": "intake"})
        );
        let Json(soundwave) = role_purpose(Path("soundwave".into()))
            .await
            .ok()
            .expect("planning purpose");
        assert_eq!(
            serde_json::to_value(soundwave).expect("purpose JSON")["purpose"],
            "planning"
        );
    }
}
