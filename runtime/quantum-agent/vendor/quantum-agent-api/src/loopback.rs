//! The in-process transport of `get_client()` without a URL, inside graphs this server runs:
//! upstream's server calls `configure_loopback_transports(app)`, so such a client sends its
//! requests to the server's own ASGI app through the unauthenticated `/noauth` path (no network,
//! no custom auth). Here the requests go to the server's own router (`oneshot`), marked as the
//! server's own (the bypass relative webhooks use), with the `mount_prefix` added.

use std::sync::Arc;

use axum::body::Body;
use axum::http;
use tower::ServiceExt;

/// Install the transport for `router` (the server's full router) and keep it as this server's own
/// (its relative webhooks).
pub fn install(app: &crate::App, router: axum::Router) {
    let svc = service(router, app.settings.webhooks.loopback_secret.clone(), app.http_cfg.mount_prefix.clone());
    let _ = app.self_call.set(svc.clone());
    quantum_agent_sdk::configure_loopback_transport(svc);
}

fn service(router: axum::Router, loopback_secret: String, mount_prefix: Option<String>) -> quantum_agent_sdk::LoopbackService {
    let prefix = mount_prefix.unwrap_or_default();
    Arc::new(move |req: http::Request<bytes::Bytes>| {
        let (router, secret, prefix) = (router.clone(), loopback_secret.clone(), prefix.clone());
        Box::pin(async move {
            let (mut parts, body) = req.into_parts();
            // the client's base URL is `http://api`: keep the path and query under the prefix
            let pq = parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
            parts.uri = format!("{prefix}{pq}").parse().map_err(|e| format!("loopback uri: {e}"))?;
            if let Ok(v) = http::HeaderValue::from_str(&secret) {
                parts.headers.insert(crate::webhook::LOOPBACK_HEADER, v);
            }
            // the router never fails (its error type is `Infallible`)
            let Ok(resp) = router.oneshot(http::Request::from_parts(parts, Body::from(body))).await;
            let (parts, body) = resp.into_parts();
            let body = reqwest::Body::wrap_stream(http_body_util::BodyDataStream::new(body));
            Ok(http::Response::from_parts(parts, body))
        })
    })
}
