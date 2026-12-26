//! Custom authentication and authorization (`langgraph_sdk.Auth`, `quantum-agent.json` `auth`).
//!
//! An [`Auth`] has one authenticate handler (`@auth.authenticate`), which turns a request into an
//! [`AuthUser`] or rejects it with an [`AuthError`] (`Auth.exceptions.HTTPException`), and any
//! number of resource/action handlers (`@auth.on.threads.create`, `@auth.on.store`, `@auth.on`),
//! which may change the request's value (e.g. stamp an owner into `metadata`), deny it (403
//! `Forbidden`), or return a filter that every record the request reads or changes must match.
//!
//! Semantics follow the reference server (`langgraph_api.auth.custom`,
//! `langgraph_runtime_inmem.ops`):
//!
//! - Handler lookup: `(resource, action)`, `(resource, "*")`, `("*", action)`, `("*", "*")`
//!   (the global handler); the first match runs; without one the request is allowed.
//! - Authenticate errors are answered as `{"detail": …}` with 401 when the error's status is
//!   401 and 403 otherwise. Resource handler errors keep their status, detail and headers.
//! - Filters are matched against a record's `metadata`: `{k: v}` / `{k: {"$eq": v}}` (present
//!   and equal), `{k: {"$contains": x}}` (a list holding `x`, or every element of a list `x`),
//!   `$or` / `$and` (lists of at least two filters), nesting at most 2 levels.
//! - Paths outside the protected API (`/ok`, `/info`, `/metrics`, `/docs`, `/openapi.json`) and
//!   `GET /ui/*` are not authenticated.
//! - In local development (`QUANTUM_AGENT_API_VARIANT=local_dev`, as `quantum-agent dev`
//!   sets it), a request with `x-auth-scheme: langsmith` is the Studio user
//!   (`StudioUser("langgraph-studio-user")`, not authenticated, no permissions) unless
//!   `disable_studio_auth`; resource handlers still run for it.
//! - `auth.cache` (`cache_keys`, `ttl_seconds` 60, `max_size` 1000): successful authenticate
//!   results are kept per the values of the `cache_keys` headers the request carries (no cached
//!   decision without one of them), least recently used first out, as upstream's out-of-process
//!   (JS) authenticate caches them; failures are not cached. Upstream applies it to JS auth only
//!   because Python auth runs in process; a Rust authenticate handler also runs in process but may
//!   call out (an identity provider), so the cache saves those calls the same way.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::error::ApiError;

/// An authenticated (or Studio) user (`MinimalUserDict` / `BaseUser`).
#[derive(Clone, Debug, PartialEq)]
pub struct AuthUser {
    pub identity: String,
    pub display_name: Option<String>,
    pub is_authenticated: bool,
    pub permissions: Vec<String>,
    /// Other fields of the user dict the handler returned (kept in `langgraph_auth_user`).
    pub extra: Map<String, Value>,
    /// `Some("StudioUser")` for the Studio user.
    pub kind: Option<String>,
}

impl AuthUser {
    /// A user with this identity (authenticated, no permissions).
    pub fn new(identity: impl Into<String>) -> Self {
        AuthUser { identity: identity.into(), display_name: None, is_authenticated: true, permissions: Vec::new(), extra: Map::new(), kind: None }
    }

    pub fn permissions<I: IntoIterator<Item = S>, S: Into<String>>(mut self, p: I) -> Self {
        self.permissions = p.into_iter().map(Into::into).collect();
        self
    }

    pub fn display_name(mut self, n: impl Into<String>) -> Self {
        self.display_name = Some(n.into());
        self
    }

    /// An extra field of the user dict.
    pub fn field(mut self, k: impl Into<String>, v: Value) -> Self {
        self.extra.insert(k.into(), v);
        self
    }

    /// A user from a returned dict (`{"identity", "permissions"?, "display_name"?,
    /// "is_authenticated"?, …}`) or a string identity (`_normalize_auth_response`).
    pub fn from_value(v: Value) -> Result<Self, String> {
        match v {
            Value::String(s) => Ok(AuthUser::new(s)),
            Value::Object(mut m) => {
                let identity = match m.remove("identity") {
                    Some(Value::String(s)) => s,
                    _ => {
                        return Err("Expected a BaseUser instance with required property: identity (str). Optional properties are: \
                                    is_authenticated (bool, defaults to True) and display_name (str, defaults to identity). Got dict instead"
                            .into());
                    }
                };
                let permissions = match m.remove("permissions") {
                    Some(Value::Array(a)) => a.into_iter().filter_map(|p| p.as_str().map(String::from)).collect(),
                    _ => Vec::new(),
                };
                let display_name = m.remove("display_name").and_then(|d| d.as_str().map(String::from));
                let is_authenticated = m.remove("is_authenticated").and_then(|b| b.as_bool()).unwrap_or(true);
                Ok(AuthUser { identity, display_name, is_authenticated, permissions, extra: m, kind: None })
            }
            other => Err(format!(
                "Expected a BaseUser instance with required property: identity (str). Optional properties are: is_authenticated (bool, \
                 defaults to True) and display_name (str, defaults to identity). Got {} instead",
                json_type(&other)
            )),
        }
    }

    /// The Studio user of local development.
    pub fn studio() -> Self {
        AuthUser {
            identity: "langgraph-studio-user".into(),
            display_name: None,
            is_authenticated: false,
            permissions: Vec::new(),
            extra: Map::new(),
            kind: Some("StudioUser".into()),
        }
    }

    pub fn display(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.identity)
    }

    /// `user.dict()` as runs record it in `langgraph_auth_user`.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        if let Some(k) = &self.kind {
            m.insert("kind".into(), json!(k));
        }
        m.insert("identity".into(), json!(self.identity));
        m.insert("is_authenticated".into(), json!(self.is_authenticated));
        m.insert("display_name".into(), json!(self.display()));
        m.insert("permissions".into(), json!(self.permissions));
        for (k, v) in &self.extra {
            m.entry(k.clone()).or_insert_with(|| v.clone());
        }
        Value::Object(m)
    }
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `Auth.exceptions.HTTPException`: a status (401 by default), a detail (the status phrase by
/// default) and response headers.
#[derive(Clone, Debug)]
pub struct AuthError {
    pub status: StatusCode,
    pub detail: String,
    pub headers: Vec<(String, String)>,
}

impl AuthError {
    /// 401 `Unauthorized`.
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, None)
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, Some(detail.into()))
    }

    /// `HTTPException(status_code, detail)`; `detail` defaults to the status phrase.
    pub fn new(status: StatusCode, detail: Option<String>) -> Self {
        let detail = detail.unwrap_or_else(|| status.canonical_reason().unwrap_or("Error").to_string());
        AuthError { status, detail, headers: Vec::new() }
    }

    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn response(&self, status: StatusCode) -> Response {
        let mut r = (status, axum::Json(json!({"detail": self.detail}))).into_response();
        for (k, v) in &self.headers {
            if let (Ok(k), Ok(v)) = (HeaderName::try_from(k.as_str()), HeaderValue::from_str(v)) {
                r.headers_mut().insert(k, v);
            }
        }
        r
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        let mut a = ApiError::new(e.status, e.detail);
        a.headers = e.headers;
        a
    }
}

/// What an authenticate handler sees of the request.
#[derive(Clone, Debug)]
pub struct AuthRequest {
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
    /// Query parameters in order.
    pub query_params: Vec<(String, String)>,
    /// The `Authorization` header.
    pub authorization: Option<String>,
}

impl AuthRequest {
    /// A header value as text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn query(&self, name: &str) -> Option<&str> {
        self.query_params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// The context of a resource handler (`AuthContext`).
#[derive(Clone, Debug)]
pub struct AuthContext {
    pub user: AuthUser,
    pub permissions: Vec<String>,
    pub resource: String,
    pub action: String,
}

/// A resource handler's decision.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// `None` / `True`.
    Allow,
    /// `False`: 403 `Forbidden`.
    Deny,
    /// A filter dict records must match.
    Filter(Map<String, Value>),
}

/// A resource handler's result: the decision and the (possibly changed) value.
#[derive(Clone, Debug)]
pub struct Handled {
    pub verdict: Verdict,
    pub value: Value,
}

impl Handled {
    pub fn allow(value: Value) -> Self {
        Handled { verdict: Verdict::Allow, value }
    }
    pub fn deny(value: Value) -> Self {
        Handled { verdict: Verdict::Deny, value }
    }
    pub fn filter(value: Value, filter: Value) -> Self {
        let f = match filter {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        Handled { verdict: Verdict::Filter(f), value }
    }
}

type AuthenticateFn = Arc<dyn Fn(AuthRequest) -> BoxFuture<'static, Result<AuthUser, AuthError>> + Send + Sync>;
type OnFn = Arc<dyn Fn(AuthContext, Value) -> BoxFuture<'static, Result<Handled, AuthError>> + Send + Sync>;

/// The custom auth of a server (`Auth()`).
#[derive(Clone, Default)]
pub struct Auth {
    authenticate: Option<AuthenticateFn>,
    handlers: HashMap<(String, String), OnFn>,
    /// `auth.disable_studio_auth`.
    pub disable_studio_auth: bool,
    /// Treat `x-auth-scheme: langsmith` requests as the Studio user (local development).
    pub studio_local_dev: bool,
    /// `auth.cache`.
    pub cache: Option<Arc<AuthCache>>,
}

/// Cached users by `(header, value)` pairs, least recently used first.
type CacheEntries = indexmap::IndexMap<Vec<(String, String)>, (std::time::Instant, AuthUser)>;

/// `auth.cache`: successful authenticate results by the values of `cache_keys` headers.
pub struct AuthCache {
    keys: Vec<String>,
    ttl: std::time::Duration,
    max_size: usize,
    entries: std::sync::Mutex<CacheEntries>,
}

impl AuthCache {
    /// From the `auth.cache` object (`cache_keys` must be a list, as upstream checks).
    pub fn from_json(v: &Value) -> Result<Option<Self>, String> {
        let Some(o) = v.as_object().filter(|o| !o.is_empty()) else {
            return Ok(None);
        };
        let keys = match o.get("cache_keys") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a.iter().map(|k| k.as_str().map(str::to_lowercase).ok_or_else(|| format!("QUANTUM_AGENT_AUTH.cache.cache_keys must be a list. Got: {}", Value::Array(a.clone())))).collect::<Result<_, _>>()?,
            Some(other) => return Err(format!("QUANTUM_AGENT_AUTH.cache.cache_keys must be a list. Got: {other}")),
        };
        let ttl = o.get("ttl_seconds").and_then(Value::as_f64).unwrap_or(60.0).max(0.0);
        let max_size = o.get("max_size").and_then(Value::as_u64).unwrap_or(1000) as usize;
        Ok(Some(AuthCache { keys, ttl: std::time::Duration::from_secs_f64(ttl), max_size, entries: Default::default() }))
    }

    fn key(&self, req: &AuthRequest) -> Option<Vec<(String, String)>> {
        let k: Vec<(String, String)> = self.keys.iter().filter_map(|h| req.header(h).map(|v| (h.clone(), v.to_string()))).collect();
        (!k.is_empty()).then_some(k)
    }

    fn get(&self, key: &[(String, String)]) -> Option<AuthUser> {
        let mut m = self.entries.lock().unwrap();
        let i = m.get_index_of(key)?;
        if m[i].0.elapsed() >= self.ttl {
            m.shift_remove_index(i);
            return None;
        }
        let last = m.len() - 1;
        m.move_index(i, last);
        Some(m[last].1.clone())
    }

    fn put(&self, key: Vec<(String, String)>, user: AuthUser) {
        let mut m = self.entries.lock().unwrap();
        m.shift_remove(&key);
        m.insert(key, (std::time::Instant::now(), user));
        while m.len() > self.max_size {
            m.shift_remove_index(0);
        }
    }
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth").field("authenticate", &self.authenticate.is_some()).field("handlers", &self.handlers.keys().collect::<Vec<_>>()).finish()
    }
}

const RESOURCES: &[&str] = &["threads", "assistants", "crons", "store", "*"];

impl Auth {
    pub fn new() -> Self {
        Auth { studio_local_dev: std::env::var("QUANTUM_AGENT_API_VARIANT").is_ok_and(|v| v == "local_dev"), ..Default::default() }
    }

    /// `@auth.authenticate`.
    pub fn authenticate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(AuthRequest) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<AuthUser, AuthError>> + Send + 'static,
    {
        self.authenticate = Some(Arc::new(move |r| Box::pin(f(r))));
        self
    }

    /// `@auth.on.<resource>.<action>`; `"*"` for any resource or action (`("*", "*")` is the
    /// global `@auth.on`). Registering a pair twice panics, as upstream raises.
    pub fn on<F, Fut>(mut self, resource: &str, action: &str, f: F) -> Self
    where
        F: Fn(AuthContext, Value) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Handled, AuthError>> + Send + 'static,
    {
        assert!(RESOURCES.contains(&resource), "unknown auth resource {resource:?}");
        let key = (resource.to_string(), action.to_string());
        assert!(!self.handlers.contains_key(&key), "Handler already set for {resource}, {action}.");
        self.handlers.insert(key, Arc::new(move |c, v| Box::pin(f(c, v))));
        self
    }

    pub fn has_authenticate(&self) -> bool {
        self.authenticate.is_some()
    }

    fn handler(&self, resource: &str, action: &str) -> Option<&OnFn> {
        [(resource, action), (resource, "*"), ("*", action), ("*", "*")]
            .iter()
            .find_map(|(r, a)| self.handlers.get(&(r.to_string(), a.to_string())))
    }

    /// Authenticate a request; the error is the response to send.
    pub async fn authenticate_request(&self, req: AuthRequest) -> Result<AuthUser, Box<Response>> {
        if self.studio_local_dev && !self.disable_studio_auth && req.header("x-auth-scheme") == Some("langsmith") {
            return Ok(AuthUser::studio());
        }
        let Some(f) = &self.authenticate else {
            return Ok(AuthUser { identity: String::new(), is_authenticated: false, ..AuthUser::new("") });
        };
        let cache_key = self.cache.as_ref().and_then(|c| c.key(&req));
        if let (Some(c), Some(k)) = (&self.cache, &cache_key)
            && let Some(u) = c.get(k)
        {
            return Ok(u);
        }
        match f(req).await {
            Ok(u) => {
                if let (Some(c), Some(k)) = (&self.cache, cache_key) {
                    c.put(k, u.clone());
                }
                Ok(u)
            }
            Err(e) => {
                let code = if e.status == StatusCode::UNAUTHORIZED { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN };
                Err(Box::new(e.response(code)))
            }
        }
    }
}

/// The authenticated user of one request (a request extension; `None` without custom auth).
#[derive(Clone, Debug, Default)]
pub struct ReqAuth(pub Option<Arc<AuthUser>>);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ReqAuth {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<ReqAuth>().cloned().unwrap_or_default())
    }
}

impl ReqAuth {
    pub fn user(&self) -> Option<&AuthUser> {
        self.0.as_deref()
    }

    /// `langgraph_auth_user`, `langgraph_auth_user_id`, `langgraph_auth_permissions` for a run's
    /// configurable (no-auth values without custom auth).
    pub fn configurable(&self) -> [(&'static str, Value); 3] {
        match self.user() {
            Some(u) => [
                ("langgraph_auth_user", if u.is_authenticated || u.kind.is_some() { u.to_json() } else { Value::Null }),
                ("langgraph_auth_user_id", json!(u.identity)),
                ("langgraph_auth_permissions", json!(u.permissions)),
            ],
            None => [("langgraph_auth_user", Value::Null), ("langgraph_auth_user_id", json!("")), ("langgraph_auth_permissions", json!([]))],
        }
    }

    pub fn identity(&self) -> Option<&str> {
        self.user().map(|u| u.identity.as_str())
    }
}

/// Run the resource handler for `(resource, action)` on `value`: the filter to apply (if any) and
/// the value as the handler left it. No custom auth, or no handler: allowed unchanged.
pub async fn handle_event(auth: Option<&Auth>, who: &ReqAuth, resource: &str, action: &str, value: Value) -> Result<(Option<Map<String, Value>>, Value), ApiError> {
    let (Some(auth), Some(user)) = (auth, who.user()) else { return Ok((None, value)) };
    let Some(h) = auth.handler(resource, action) else { return Ok((None, value)) };
    let ctx = AuthContext { user: user.clone(), permissions: user.permissions.clone(), resource: resource.into(), action: action.into() };
    let out = h(ctx, value).await.map_err(ApiError::from)?;
    match out.verdict {
        Verdict::Allow => Ok((None, out.value)),
        Verdict::Deny => Err(ApiError::new(StatusCode::FORBIDDEN, "Forbidden")),
        Verdict::Filter(f) => {
            validate_filter(&f, 0)?;
            Ok(((!f.is_empty()).then_some(f), out.value))
        }
    }
}

const TOO_DEEP: &str = "Your auth handler returned a filter with too many nested operators. The maximum depth for nested operators is 2. Please simplify your filter.";

fn bad_group(op: &str) -> ApiError {
    ApiError::internal(format!(
        "Your auth handler returned a filter with an invalid {op} operator. The {op} operator must be a list of at least 2 filter objects. Check the filter returned by your auth handler."
    ))
}

/// `_validate_filter_structure`.
pub fn validate_filter(f: &Map<String, Value>, level: usize) -> Result<(), ApiError> {
    if level > 2 {
        return Err(ApiError::internal(TOO_DEEP));
    }
    for op in ["$or", "$and"] {
        if let Some(g) = f.get(op) {
            let groups = g.as_array().filter(|a| a.len() >= 2).ok_or_else(|| bad_group(op))?;
            for grp in groups {
                validate_filter(grp.as_object().ok_or_else(|| bad_group(op))?, level + 1)?;
            }
            let rest: Map<String, Value> = f.iter().filter(|(k, _)| *k != op).map(|(k, v)| (k.clone(), v.clone())).collect();
            if !rest.is_empty() {
                validate_filter(&rest, level + 1)?;
            }
        }
    }
    Ok(())
}

/// `_check_filter_match`: does `metadata` pass the auth filter?
pub fn filter_matches(metadata: &Map<String, Value>, f: &Map<String, Value>) -> bool {
    matches_at(metadata, f)
}

/// The depth limit is checked when a handler returns the filter (`validate_filter`).
fn matches_at(md: &Map<String, Value>, f: &Map<String, Value>) -> bool {
    if f.is_empty() {
        return true;
    }
    for op in ["$or", "$and"] {
        if let Some(groups) = f.get(op).and_then(Value::as_array) {
            let hit = |g: &Value| g.as_object().is_some_and(|g| matches_at(md, g));
            let ok = if op == "$or" { groups.iter().any(hit) } else { groups.iter().all(hit) };
            if !ok {
                return false;
            }
            let rest: Map<String, Value> = f.iter().filter(|(k, _)| *k != op).map(|(k, v)| (k.clone(), v.clone())).collect();
            return rest.is_empty() || matches_at(md, &rest);
        }
    }
    for (k, want) in f {
        let have = md.get(k);
        match want {
            Value::Object(o) if !o.is_empty() => {
                let (op, fv) = o.iter().next().expect("non-empty");
                match op.as_str() {
                    "$eq" => {
                        if have != Some(fv) {
                            return false;
                        }
                    }
                    "$contains" => {
                        let Some(Value::Array(list)) = have else { return false };
                        let ok = match fv {
                            Value::Array(items) => items.iter().all(|x| list.contains(x)),
                            x => list.contains(x),
                        };
                        if !ok {
                            return false;
                        }
                    }
                    // other operators are ignored, as upstream
                    _ => {}
                }
            }
            v => {
                if have != Some(v) {
                    return false;
                }
            }
        }
    }
    true
}

/// Combine an optional auth filter check over a record's metadata.
pub fn passes(metadata: &Map<String, Value>, f: Option<&Map<String, Value>>) -> bool {
    f.is_none_or(|f| filter_matches(metadata, f))
}

/// Paths served without authentication (the reference's unprotected meta routes; `GET /ui/*`
/// assets).
pub fn is_public(method: &Method, path: &str) -> bool {
    matches!(path, "/" | "/ok" | "/info" | "/metrics" | "/docs" | "/openapi.json") || (method == Method::GET && path.starts_with("/ui"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn filters() {
        let md = m(json!({"owner": "a", "tags": ["x", "y"], "n": 1}));
        assert!(filter_matches(&md, &m(json!({"owner": "a"}))));
        assert!(!filter_matches(&md, &m(json!({"owner": "b"}))));
        assert!(!filter_matches(&md, &m(json!({"missing": null}))));
        assert!(filter_matches(&md, &m(json!({"owner": {"$eq": "a"}}))));
        assert!(filter_matches(&md, &m(json!({"tags": {"$contains": "x"}}))));
        assert!(filter_matches(&md, &m(json!({"tags": {"$contains": ["x", "y"]}}))));
        assert!(!filter_matches(&md, &m(json!({"tags": {"$contains": ["x", "z"]}}))));
        assert!(!filter_matches(&md, &m(json!({"owner": {"$contains": "a"}}))));
        assert!(filter_matches(&md, &m(json!({"$or": [{"owner": "b"}, {"n": 1}]}))));
        assert!(!filter_matches(&md, &m(json!({"$or": [{"owner": "b"}, {"n": 1}], "owner": "c"}))));
        assert!(filter_matches(&md, &m(json!({"$and": [{"owner": "a"}, {"n": 1}]}))));
        assert!(validate_filter(&m(json!({"$or": [{"a": 1}]})), 0).is_err());
        assert!(validate_filter(&m(json!({"$or": [{"$or": [{"$or": [{"a": 1}, {"a": 2}]}, {"b": 1}]}, {"c": 1}]})), 0).is_err());
        assert!(validate_filter(&m(json!({"$or": [{"$and": [{"a": 1}, {"a": 2}]}, {"c": 1}]})), 0).is_ok());
    }

    #[tokio::test]
    async fn authenticate_cache_by_header_values() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = calls.clone();
        let mut a = Auth::new().authenticate(move |r: AuthRequest| {
            let c = c.clone();
            async move {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                match r.header("authorization") {
                    Some(t) if t != "bad" => Ok(AuthUser::new(t)),
                    _ => Err(AuthError::new(StatusCode::UNAUTHORIZED, None)),
                }
            }
        });
        a.cache = AuthCache::from_json(&json!({"cache_keys": ["Authorization"], "ttl_seconds": 60, "max_size": 1})).unwrap().map(Arc::new);
        let req = |tok: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(t) = tok {
                headers.insert("authorization", HeaderValue::from_str(t).unwrap());
            }
            AuthRequest { method: Method::GET, path: "/threads".into(), headers, query_params: vec![], authorization: tok.map(String::from) }
        };
        let n = || calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(a.authenticate_request(req(Some("u1"))).await.unwrap().identity, "u1");
        assert_eq!(a.authenticate_request(req(Some("u1"))).await.unwrap().identity, "u1");
        assert_eq!(n(), 1, "second request answered from the cache");
        assert!(a.authenticate_request(req(Some("bad"))).await.is_err());
        assert!(a.authenticate_request(req(Some("bad"))).await.is_err());
        assert_eq!(n(), 3, "failures are not cached");
        a.authenticate_request(req(Some("u2"))).await.unwrap();
        a.authenticate_request(req(Some("u1"))).await.unwrap();
        assert_eq!(n(), 5, "max_size 1: u2 evicted u1");
        assert!(a.authenticate_request(req(None)).await.is_err());
        assert_eq!(n(), 6, "no cache key header, no cached decision");
        assert!(AuthCache::from_json(&json!({"cache_keys": "authorization"})).is_err());
        let zero = AuthCache::from_json(&json!({"cache_keys": ["x"], "ttl_seconds": 0})).unwrap().unwrap();
        zero.put(vec![("x".into(), "1".into())], AuthUser::new("z"));
        assert!(zero.get(&[("x".into(), "1".into())]).is_none(), "expired");
    }

    #[test]
    fn handler_lookup_order() {
        let a = Auth::new()
            .on("threads", "create", |_, v| async move { Ok(Handled::allow(v)) })
            .on("threads", "*", |_, v| async move { Ok(Handled::deny(v)) })
            .on("*", "*", |_, v| async move { Ok(Handled::filter(v, json!({"g": 1}))) });
        assert!(a.handler("threads", "create").is_some());
        assert!(a.handler("threads", "read").is_some());
        assert!(a.handler("store", "put").is_some());
    }

    #[test]
    fn users() {
        let u = AuthUser::from_value(json!({"identity": "u1", "permissions": ["r"], "role": "admin"})).unwrap();
        assert_eq!(u.to_json(), json!({"identity": "u1", "is_authenticated": true, "display_name": "u1", "permissions": ["r"], "role": "admin"}));
        assert_eq!(AuthUser::from_value(json!("u2")).unwrap().identity, "u2");
        assert!(AuthUser::from_value(json!(3)).is_err());
    }
}
