//! Read-only operator metadata used by the local CLI and TUI.

use axum::{Json, Router, extract::Path, http::StatusCode, routing::get};
use serde::Serialize;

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

pub fn routes() -> Router {
    Router::new().route("/_decepticon/roles/{role}/purpose", get(role_purpose))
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
