//! Loopback-only observation API. There is no execution route or fallback proxy.

use super::policy;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{net::Ipv4Addr, time::Duration};

fn denied() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error":policy::DENIED}))).into_response()
}

async fn route(State(host): State<String>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    if parts.uri.authority().is_some()
        || headers.get_all(header::HOST).iter().count() != 1
        || headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(host.as_str())
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers.contains_key("x-http-method-override")
        || headers
            .get(header::CONTENT_LENGTH)
            .is_some_and(|v| v != "0")
    {
        return denied();
    }
    let Some(request) =
        policy::authorize(parts.method.as_str(), parts.uri.path(), parts.uri.query())
    else {
        return denied();
    };
    if !matches!(
        tokio::time::timeout(Duration::from_secs(1), to_bytes(body, 0)).await,
        Ok(Ok(_))
    ) {
        return denied();
    }
    match policy::report(request).await {
        Ok(report) => Json(report).into_response(),
        Err(reason) => (StatusCode::BAD_GATEWAY, Json(json!({"error":reason}))).into_response(),
    }
}

pub(super) async fn serve(port: u16) -> Result<(), &'static str> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| "Cannot bind observation server")?;
    let host = listener
        .local_addr()
        .map_err(|_| "No loopback address")?
        .to_string();
    let app = Router::new()
        .fallback(route)
        .with_state(host.clone())
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response.headers_mut().insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    header::HeaderValue::from_static("nosniff"),
                );
                response
            },
        ));
    println!("http://{host}");
    axum::serve(listener, app)
        .await
        .map_err(|_| "Observation server failed")
}
