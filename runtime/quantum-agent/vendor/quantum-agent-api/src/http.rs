//! `quantum-agent.json` `http` options (`QUANTUM_AGENT_HTTP`) and custom routes (`http.app`).
//!
//! - `disable_assistants` / `disable_threads` / `disable_runs` (also crons) / `disable_store` /
//!   `disable_ui` / `disable_mcp` / `disable_a2a`: the route group is not mounted;
//!   `disable_meta`: only `GET /ok` (`{"ok": true}`) of the meta routes; `disable_webhooks`:
//!   run/cron `webhook`s are dropped.
//! - `cors`: `allow_origins`, `allow_methods`, `allow_headers`, `allow_credentials`,
//!   `allow_origin_regex`, `expose_headers`, `max_age`. Without it every origin is allowed
//!   (`CORS_ALLOW_ORIGINS`, default `*`) with the pagination/location headers exposed.
//! - `mount_prefix` (or `MOUNT_PREFIX`): the API under a path prefix; `/ok` stays at the root.
//! - `configurable_headers` `{includes, excludes}` (glob `*`): request headers copied into a
//!   run's `configurable` (none by default; `authorization` and API keys never).
//! - `app` (`with_routes`): an axum router merged with the API — its routes win over the core
//!   routes and over `/`, `/info`, but not over `/ok`, `/metrics`, `/docs`, `/openapi.json`;
//!   it is authenticated only with `enable_custom_route_auth`.

use axum::http::HeaderMap;
use serde_json::{Map, Value, json};

/// `http` settings plus the custom router.
#[derive(Clone, Default)]
pub struct HttpConfig {
    pub app: Option<axum::Router>,
    pub options: HttpOptions,
}

/// Header include/exclude globs (`configurable_headers`, `logging_headers`).
#[derive(Clone, Debug, Default)]
pub struct HeaderPatterns {
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
}

impl HeaderPatterns {
    fn parse(v: Option<&Value>) -> Self {
        let list = |k1: &str, k2: &str| -> Vec<String> {
            v.and_then(|v| v.get(k1).or_else(|| v.get(k2)))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_ascii_lowercase)).collect())
                .unwrap_or_default()
        };
        HeaderPatterns { includes: list("includes", "include"), excludes: list("excludes", "exclude") }
    }

    /// `pattern_matches`: excluded wins; with includes, only matching ones; else none.
    pub fn matches(&self, key: &str) -> bool {
        if self.excludes.iter().any(|p| glob(p, key)) {
            return false;
        }
        !self.includes.is_empty() && self.includes.iter().any(|p| glob(p, key))
    }
}

/// `translate_pattern`: literals and `*` only, anchored.
pub fn glob(pat: &str, s: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    if parts.len() == 1 {
        return pat == s;
    }
    let mut rest = s;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(p) else { return false };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(p);
        } else {
            let Some(at) = rest.find(p) else { return false };
            rest = &rest[at + p.len()..];
        }
    }
    true
}

/// CORS settings (`http.cors`).
#[derive(Clone, Debug, Default)]
pub struct CorsOptions {
    pub allow_origins: Vec<String>,
    pub allow_methods: Vec<String>,
    pub allow_headers: Vec<String>,
    pub allow_credentials: bool,
    pub allow_origin_regex: Option<String>,
    pub expose_headers: Vec<String>,
    pub max_age: Option<u64>,
}

/// `http` options (JSON as in `quantum-agent.json`).
#[derive(Clone, Debug, Default)]
pub struct HttpOptions {
    pub disable_assistants: bool,
    pub disable_threads: bool,
    pub disable_runs: bool,
    pub disable_store: bool,
    pub disable_meta: bool,
    pub disable_webhooks: bool,
    pub disable_ui: bool,
    pub disable_mcp: bool,
    pub disable_a2a: bool,
    /// `disable_event_streaming`: no v2 event streaming routes (`/threads/{id}/stream/events`, `/threads/{id}/commands`).
    pub disable_event_streaming: bool,
    pub enable_custom_route_auth: bool,
    pub mount_prefix: Option<String>,
    pub cors: Option<CorsOptions>,
    pub configurable_headers: HeaderPatterns,
    pub logging_headers: HeaderPatterns,
    /// `middleware_order`: `"middleware_first"` (default) or `"auth_first"`. Custom routes carry
    /// their middleware as tower layers on their own router, which always runs inside the auth
    /// layer (`enable_custom_route_auth`); the setting is validated and kept for parity.
    pub middleware_order: String,
}

const RESERVED_CONFIGURABLE: &[&str] = &[
    "langgraph_auth_user",
    "langgraph_auth_user_id",
    "langgraph_auth_permissions",
    "run_id",
    "thread_id",
    "graph_id",
    "assistant_id",
    "user_id",
    "cron_id",
    "checkpoint_id",
    "checkpoint_ns",
    "checkpoint_map",
    "langgraph_request_id",
];

impl HttpOptions {
    /// Parse `http` (unknown keys are ignored; `app` is code, given with `with_routes`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let o = v.as_object().ok_or("`http` must be an object")?;
        let b = |k: &str| o.get(k).and_then(Value::as_bool).unwrap_or(false);
        let mount_prefix = match std::env::var("MOUNT_PREFIX").ok().filter(|s| !s.is_empty()).or_else(|| o.get("mount_prefix").and_then(Value::as_str).map(String::from)) {
            None => None,
            Some(p) => {
                if !p.starts_with('/') {
                    return Err(format!("mount_prefix must start with '/', got {p:?}"));
                }
                let p = p.strip_suffix('/').unwrap_or(&p).to_string();
                if p == "/noauth" || p.starts_with("/noauth/") {
                    return Err("mount_prefix cannot be /noauth (reserved)".into());
                }
                (!p.is_empty()).then_some(p)
            }
        };
        let cors = o.get("cors").filter(|c| !c.is_null()).map(|c| {
            let list = |k: &str| c.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let mut origins: Vec<String> = list("allow_origins");
            if c.get("allow_origins").is_none() {
                origins = env_origins();
            }
            CorsOptions {
                allow_origins: origins,
                allow_methods: list("allow_methods"),
                allow_headers: list("allow_headers"),
                allow_credentials: c.get("allow_credentials").and_then(Value::as_bool).unwrap_or(false),
                allow_origin_regex: c.get("allow_origin_regex").and_then(Value::as_str).map(String::from),
                expose_headers: list("expose_headers"),
                max_age: c.get("max_age").and_then(Value::as_u64),
            }
        });
        Ok(HttpOptions {
            disable_assistants: b("disable_assistants"),
            disable_threads: b("disable_threads"),
            disable_runs: b("disable_runs"),
            disable_store: b("disable_store"),
            disable_meta: b("disable_meta"),
            disable_webhooks: b("disable_webhooks"),
            disable_ui: b("disable_ui"),
            disable_mcp: b("disable_mcp"),
            disable_a2a: b("disable_a2a"),
            disable_event_streaming: b("disable_event_streaming"),
            enable_custom_route_auth: b("enable_custom_route_auth"),
            mount_prefix,
            cors,
            configurable_headers: HeaderPatterns::parse(o.get("configurable_headers")),
            logging_headers: HeaderPatterns::parse(o.get("logging_headers")),
            middleware_order: match o.get("middleware_order").and_then(Value::as_str) {
                None => "middleware_first".into(),
                Some(m @ ("auth_first" | "middleware_first")) => m.into(),
                Some(m) => return Err(format!("http.middleware_order must be 'auth_first' or 'middleware_first', got {m:?}")),
            },
        })
    }

    /// `get_configurable_headers`: request headers for a run's `configurable`.
    pub fn configurable_headers(&self, headers: &HeaderMap) -> Map<String, Value> {
        let mut out = Map::new();
        for (k, v) in headers {
            let key = k.as_str();
            let Ok(val) = v.to_str() else { continue };
            if key == "langsmith-trace" {
                out.insert(key.into(), json!(val));
                continue;
            }
            if matches!(key, "x-api-key" | "x-service-key" | "x-tenant-id" | "authorization") || RESERVED_CONFIGURABLE.contains(&key) {
                continue;
            }
            if self.configurable_headers.matches(key) {
                out.insert(key.into(), json!(val));
            }
        }
        out
    }

    /// The effective CORS settings: the configured ones (Starlette defaults for missing keys,
    /// origins from `CORS_ALLOW_ORIGINS` when not given), or the reference's default (every
    /// origin, methods and headers, the pagination/location headers exposed).
    pub fn cors_effective(&self) -> CorsOptions {
        match &self.cors {
            Some(c) => {
                let mut c = c.clone();
                if c.allow_methods.is_empty() {
                    c.allow_methods = vec!["GET".into()];
                }
                if c.max_age.is_none() {
                    c.max_age = Some(600);
                }
                c
            }
            None => {
                let origins = env_origins();
                CorsOptions {
                    allow_credentials: !origins.iter().any(|o| o == "*"),
                    allow_origins: origins,
                    allow_methods: vec!["*".into()],
                    allow_headers: vec!["*".into()],
                    allow_origin_regex: None,
                    expose_headers: ["x-pagination-total", "x-pagination-next", "content-location", "location"].iter().map(|s| s.to_string()).collect(),
                    max_age: Some(600),
                }
            }
        }
    }
}

const ALL_METHODS: [&str; 7] = ["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"];
const SAFELISTED: [&str; 4] = ["Accept", "Accept-Language", "Content-Language", "Content-Type"];

/// Starlette's `CORSMiddleware` (what the reference serves with): requests without `Origin`
/// pass untouched; preflights are answered `OK` (200) or `Disallowed CORS origin, method,
/// headers` (400); other responses get the allow-origin / credentials / expose headers.
pub async fn cors_middleware(axum::extract::State(c): axum::extract::State<std::sync::Arc<CorsOptions>>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    let Some(origin) = req.headers().get("origin").and_then(|v| v.to_str().ok()).map(String::from) else { return next.run(req).await };
    let all_origins = c.allow_origins.iter().any(|o| o == "*");
    let all_headers = c.allow_headers.iter().any(|h| h == "*");
    let methods: Vec<String> = if c.allow_methods.iter().any(|m| m == "*") { ALL_METHODS.iter().map(|m| m.to_string()).collect() } else { c.allow_methods.clone() };
    let explicit = !all_origins || c.allow_credentials;
    let allowed = all_origins || c.allow_origin_regex.as_deref().is_some_and(|re| regex_full_match(re, &origin)) || c.allow_origins.contains(&origin);
    let set = |r: &mut axum::response::Response, k: &'static str, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            r.headers_mut().insert(k, v);
        }
    };
    if req.method() == axum::http::Method::OPTIONS && req.headers().contains_key("access-control-request-method") {
        let req_method = req.headers().get("access-control-request-method").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let req_headers = req.headers().get("access-control-request-headers").and_then(|v| v.to_str().ok()).map(String::from);
        let mut allow_headers: Vec<String> = SAFELISTED.iter().map(|s| s.to_string()).chain(c.allow_headers.iter().cloned()).collect();
        allow_headers.sort();
        allow_headers.dedup();
        let allow_headers: Vec<String> = allow_headers.iter().map(|h| h.to_lowercase()).collect();
        let mut failures = Vec::new();
        let mut h: Vec<(&'static str, String)> = Vec::new();
        if explicit {
            h.push(("vary", "Origin".into()));
        } else {
            h.push(("access-control-allow-origin", "*".into()));
        }
        h.push(("access-control-allow-methods", methods.join(", ")));
        h.push(("access-control-max-age", c.max_age.unwrap_or(600).to_string()));
        if !all_headers && !allow_headers.is_empty() {
            h.push(("access-control-allow-headers", allow_headers.join(", ")));
        }
        if c.allow_credentials {
            h.push(("access-control-allow-credentials", "true".into()));
        }
        if allowed {
            if explicit {
                h.push(("access-control-allow-origin", origin.clone()));
            }
        } else {
            failures.push("origin");
        }
        if !methods.contains(&req_method) {
            failures.push("method");
        }
        if let Some(rh) = &req_headers {
            if all_headers {
                h.push(("access-control-allow-headers", rh.clone()));
            } else if rh.split(',').any(|x| !allow_headers.contains(&x.trim().to_lowercase())) {
                failures.push("headers");
            }
        }
        let (status, text) = if failures.is_empty() { (StatusCode::OK, "OK".to_string()) } else { (StatusCode::BAD_REQUEST, format!("Disallowed CORS {}", failures.join(", "))) };
        let mut r = (status, [("content-type", "text/plain; charset=utf-8")], text).into_response();
        for (k, v) in h {
            set(&mut r, k, &v);
        }
        return r;
    }
    let has_cookie = req.headers().contains_key("cookie");
    let mut r = next.run(req).await;
    if all_origins {
        set(&mut r, "access-control-allow-origin", "*");
    }
    if c.allow_credentials {
        set(&mut r, "access-control-allow-credentials", "true");
    }
    if !c.expose_headers.is_empty() {
        set(&mut r, "access-control-expose-headers", &c.expose_headers.join(", "));
    }
    if (all_origins && has_cookie) || (!all_origins && allowed) {
        set(&mut r, "access-control-allow-origin", &origin);
        r.headers_mut().append("vary", HeaderValue::from_static("Origin"));
    }
    r
}

fn env_origins() -> Vec<String> {
    std::env::var("CORS_ALLOW_ORIGINS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "*".into()).split(',').map(|s| s.trim().to_string()).collect()
}

/// A small anchored regex matcher for `allow_origin_regex` (`.`, `*`, `+`, `?`, `[...]`,
/// `\` escapes, `^`/`$`; no groups or alternation).
pub fn regex_full_match(re: &str, s: &str) -> bool {
    let re = re.strip_prefix('^').unwrap_or(re);
    let re = re.strip_suffix('$').unwrap_or(re);
    let toks = tokenize(re);
    let chars: Vec<char> = s.chars().collect();
    match_here(&toks, &chars)
}

#[derive(Debug, Clone)]
enum Atom {
    Any,
    Lit(char),
    Class(Vec<(char, char)>, bool),
}

#[derive(Debug, Clone)]
struct Tok {
    atom: Atom,
    min: usize,
    max: usize,
}

fn tokenize(re: &str) -> Vec<Tok> {
    let c: Vec<char> = re.chars().collect();
    let mut i = 0;
    let mut out: Vec<Tok> = Vec::new();
    while i < c.len() {
        let atom = match c[i] {
            '.' => Atom::Any,
            '\\' if i + 1 < c.len() => {
                i += 1;
                match c[i] {
                    'd' => Atom::Class(vec![('0', '9')], false),
                    'w' => Atom::Class(vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
                    ch => Atom::Lit(ch),
                }
            }
            '[' => {
                let mut j = i + 1;
                let neg = c.get(j) == Some(&'^');
                if neg {
                    j += 1;
                }
                let mut ranges = Vec::new();
                while j < c.len() && c[j] != ']' {
                    let a = if c[j] == '\\' && j + 1 < c.len() {
                        j += 1;
                        c[j]
                    } else {
                        c[j]
                    };
                    if j + 2 < c.len() && c[j + 1] == '-' && c[j + 2] != ']' {
                        ranges.push((a, c[j + 2]));
                        j += 3;
                    } else {
                        ranges.push((a, a));
                        j += 1;
                    }
                }
                i = j;
                Atom::Class(ranges, neg)
            }
            ch => Atom::Lit(ch),
        };
        i += 1;
        let (min, max) = match c.get(i) {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            _ => (1, 1),
        };
        if max != 1 || min != 1 {
            i += 1;
        }
        out.push(Tok { atom, min, max });
    }
    out
}

fn atom_matches(a: &Atom, ch: char) -> bool {
    match a {
        Atom::Any => true,
        Atom::Lit(l) => *l == ch,
        Atom::Class(r, neg) => r.iter().any(|(lo, hi)| *lo <= ch && ch <= *hi) != *neg,
    }
}

fn match_here(toks: &[Tok], s: &[char]) -> bool {
    let Some((t, rest)) = toks.split_first() else { return s.is_empty() };
    let mut n = 0;
    while n < t.min {
        if n >= s.len() || !atom_matches(&t.atom, s[n]) {
            return false;
        }
        n += 1;
    }
    loop {
        if match_here(rest, &s[n..]) {
            return true;
        }
        if n >= t.max || n >= s.len() || !atom_matches(&t.atom, s[n]) {
            return false;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_and_headers() {
        assert!(glob("x-*", "x-user"));
        assert!(!glob("x-*", "y-user"));
        assert!(glob("*-id", "x-tenant-id"));
        assert!(glob("a*b*c", "aXXbYYc"));
        let o = HttpOptions::from_json(&json!({"configurable_headers": {"includes": ["x-*", "user-agent"], "excludes": ["x-secret"]}})).unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-user", "u".parse().unwrap());
        h.insert("x-secret", "s".parse().unwrap());
        h.insert("x-api-key", "k".parse().unwrap());
        h.insert("authorization", "a".parse().unwrap());
        h.insert("accept", "b".parse().unwrap());
        assert_eq!(Value::Object(o.configurable_headers(&h)), json!({"x-user": "u"}));
        assert!(HttpOptions::default().configurable_headers(&h).is_empty());
    }

    #[test]
    fn regex() {
        assert!(regex_full_match(r"https://.*\.example\.com", "https://a.example.com"));
        assert!(!regex_full_match(r"https://.*\.example\.com", "https://example.org"));
        assert!(regex_full_match(r"^http://localhost:[0-9]+$", "http://localhost:3000"));
    }

    #[test]
    fn prefix() {
        assert_eq!(HttpOptions::from_json(&json!({"mount_prefix": "/api/"})).unwrap().mount_prefix.as_deref(), Some("/api"));
        assert!(HttpOptions::from_json(&json!({"mount_prefix": "api"})).is_err());
        assert!(HttpOptions::from_json(&json!({"mount_prefix": "/noauth"})).is_err());
    }
}
