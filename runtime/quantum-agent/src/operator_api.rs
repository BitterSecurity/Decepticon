//! Read-only operator contracts used by the local CLI and TUI.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_ROE_BYTES: usize = 1_048_576;

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Purpose {
    Execution,
    Planning,
    Observation,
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

#[derive(Deserialize)]
struct OperatorRoe {
    engagement_name: String,
    #[serde(rename = "client")]
    _client: String,
    #[serde(rename = "start_date")]
    _start_date: String,
    #[serde(rename = "end_date")]
    _end_date: String,
    #[serde(rename = "engagement_type")]
    _engagement_type: EngagementType,
    #[serde(rename = "testing_window")]
    _testing_window: String,
    #[serde(default)]
    in_scope: Vec<ScopeEntry>,
    #[serde(default, rename = "out_of_scope")]
    _out_of_scope: Vec<ScopeEntry>,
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
    #[serde(default, rename = "cleanup_required")]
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

pub fn routes() -> Router {
    Router::new()
        .route("/_decepticon/roles/{role}/purpose", get(role_purpose))
        .route(
            "/_decepticon/roe/validate",
            post(validate_roe).layer(DefaultBodyLimit::max(MAX_ROE_BYTES + 1)),
        )
}

async fn validate_roe(body: Bytes) -> Result<Json<RoeValidation>, (StatusCode, Json<InvalidRoe>)> {
    if body.len() > MAX_ROE_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(InvalidRoe {
                detail: "RoE exceeds the 1 MiB document limit.".into(),
            }),
        ));
    }
    let roe: OperatorRoe = serde_json::from_slice(&body).map_err(|error| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(InvalidRoe {
                detail: format!("Invalid RoE: {error}"),
            }),
        )
    })?;
    if roe.engagement_name.trim().is_empty() || roe.authorization_reference.trim().is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(InvalidRoe {
                detail: "RoE requires a non-empty engagement_name and authorization_reference."
                    .into(),
            }),
        ));
    }
    if roe.in_scope.is_empty()
        || roe
            .in_scope
            .iter()
            .any(|entry| entry.target.trim().is_empty())
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(InvalidRoe {
                detail: "RoE requires at least one non-empty in_scope target.".into(),
            }),
        ));
    }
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
        "soundwave" => Purpose::Planning,
        "blue_cell" => Purpose::Observation,
        _ => Purpose::Execution,
    };
    Ok(Json(RolePurpose { role, purpose }))
}
