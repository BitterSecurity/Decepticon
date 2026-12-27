//! REST routes. `/v1/health` is always open; the rest needs the key, if one is
//! configured.

use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::backend::Backend;
use super::log;
use super::request::{Fields, Rejection, parse, reply};
use super::search::Find;
use crate::python_tool::strip;
use crate::python_value::python_repr_str;

/// The schema that FastAPI generates for the Python service.
const OPENAPI: &str = include_str!("openapi.json");

struct Service {
    backend: Arc<Backend>,
    api_key: Option<String>,
    started: Instant,
}

type Shared = State<Arc<Service>>;

pub(super) fn router(backend: Arc<Backend>, api_key: Option<String>) -> Router {
    let service = Service {
        backend,
        api_key,
        started: Instant::now(),
    };
    Router::new()
        .route("/v1/health", get(health).head(get_only).fallback(get_only))
        .route(
            "/openapi.json",
            get(openapi).head(get_only).fallback(get_only),
        )
        .route("/v1/skills:find", post(find_skill))
        .route("/v1/skills:load", post(load_skill))
        .route("/v1/skills:traverse", post(traverse))
        .route("/v1/skills:moc", post(moc_summary))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(not_found)
        .with_state(Arc::new(service))
}

async fn not_found() -> Rejection {
    Rejection(StatusCode::NOT_FOUND, json!("Not Found"))
}

async fn method_not_allowed() -> Rejection {
    Rejection(StatusCode::METHOD_NOT_ALLOWED, json!("Method Not Allowed"))
}

/// axum would allow `HEAD` too. The Python service does not.
async fn get_only() -> Response {
    let allow = [(header::ALLOW, "GET")];
    (allow, method_not_allowed().await).into_response()
}

/// An unexpected failure: logged here, and no detail for the caller.
fn internal(error: &Fail) -> Response {
    log("ERROR", format!("request failed: {error}"));
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

impl Service {
    fn authorize(&self, headers: &HeaderMap) -> Result<(), Rejection> {
        let Some(expected) = &self.api_key else {
            return Ok(());
        };
        let given = headers
            .get(header::AUTHORIZATION)
            .map_or(Ok(""), |value| value.to_str())
            .ok()
            .map(|value| strip(value.strip_prefix("Bearer ").unwrap_or(value)));
        if given.is_some_and(|given| given.as_bytes().ct_eq(expected.as_bytes()).into()) {
            return Ok(());
        }
        let detail = json!("invalid or missing API key");
        Err(Rejection(StatusCode::UNAUTHORIZED, detail))
    }

    /// The JSON body. As in FastAPI, broken JSON is reported before the key is
    /// checked, and wrong fields after it.
    fn body(&self, headers: &HeaderMap, body: &Bytes) -> Result<Value, Rejection> {
        let body = parse(headers, body)?;
        self.authorize(headers)?;
        Ok(body)
    }
}

async fn openapi() -> Response {
    let headers = [(header::CONTENT_TYPE, "application/json")];
    (headers, OPENAPI.trim_end()).into_response()
}

async fn health(State(service): Shared) -> Response {
    let count = service.backend.skill_count().await;
    let uptime = service.started.elapsed().as_secs();
    let body = match count {
        Ok(count) => json!({"status": "ok", "skill_count": count, "uptime_seconds": uptime}),
        Err(error) => {
            log(
                "WARNING",
                format!("health check backend probe failed: {error}"),
            );
            let message = match &error {
                Fail::Py(_, message) => message.clone(),
                other => other.to_string(),
            };
            json!({
                "status": "degraded",
                "skill_count": 0,
                "uptime_seconds": uptime,
                "error": message,
            })
        }
    };
    reply(StatusCode::OK, &body)
}

async fn find_skill(
    State(service): Shared,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Rejection> {
    let body = service.body(&headers, &body)?;
    let mut fields = Fields::new(&body)?;
    let find = Find {
        query: fields.optional("query"),
        subdomain: fields.optional("subdomain"),
        mitre_id: fields.optional("mitre_id"),
        tag: fields.optional("tag"),
        tactic_id: fields.optional("tactic_id"),
        limit: fields.integer("limit", 20),
        allowed_path_prefixes: fields.texts("allowed_path_prefixes").unwrap_or_default(),
    };
    fields.finish()?;
    match service.backend.find_skill(&find).await {
        Ok(hits) => Ok(listing("hits", hits)),
        Err(Fail::Py("ValueError", message)) => {
            Err(Rejection(StatusCode::BAD_REQUEST, json!(message)))
        }
        Err(error) => Ok(internal(&error)),
    }
}

async fn load_skill(
    State(service): Shared,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Rejection> {
    let body = service.body(&headers, &body)?;
    let mut fields = Fields::new(&body)?;
    let target = fields.required("name_or_path");
    let allowed = fields.texts("allowed_path_prefixes").unwrap_or_default();
    fields.finish()?;
    match service.backend.load_skill(&target, &allowed).await {
        Ok(Some(props)) => Ok(reply(StatusCode::OK, &json!({"props": props}))),
        Ok(None) => {
            let target = python_repr_str(&target);
            let detail = json!(format!("no Skill with name or path matching {target}"));
            Err(Rejection(StatusCode::NOT_FOUND, detail))
        }
        Err(error) => Ok(internal(&error)),
    }
}

async fn traverse(
    State(service): Shared,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Rejection> {
    let body = service.body(&headers, &body)?;
    let mut fields = Fields::new(&body)?;
    let from_path = fields.required("from_path");
    let edge_types = fields.texts("edge_types");
    let depth = fields.integer("depth", 2);
    let allowed = fields.texts("allowed_path_prefixes").unwrap_or_default();
    fields.finish()?;
    let rows = service
        .backend
        .traverse(&from_path, edge_types.as_deref(), depth, &allowed)
        .await;
    Ok(match rows {
        Ok(rows) => listing("rows", rows),
        // Python answers an unsupported edge type with 500 too.
        Err(error) => internal(&error),
    })
}

async fn moc_summary(
    State(service): Shared,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Rejection> {
    let body = service.body(&headers, &body)?;
    let mut fields = Fields::new(&body)?;
    let phase = fields.required("phase");
    let limit = fields.integer("limit", 25);
    fields.finish()?;
    Ok(match service.backend.moc_summary(&phase, limit).await {
        Ok(rows) => listing("mocs", rows.into_iter().map(Value::Object).collect()),
        Err(error) => internal(&error),
    })
}

fn listing(name: &str, rows: Vec<Value>) -> Response {
    let mut body = json!({"count": rows.len()});
    body[name] = rows.into();
    reply(StatusCode::OK, &body)
}
