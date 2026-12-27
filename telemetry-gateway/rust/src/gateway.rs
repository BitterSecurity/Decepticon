//! What the gateway accepts and how it answers. Nothing here waits or has side
//! effects; `worker` reads the request and sends the results.

use crate::json;
use crate::schema::{Batch, Issue};
use crate::tierc;

const DEFAULT_PATH: &str = "/v1/telemetry";
const DEFAULT_MAX_BODY: f64 = 262_144.0;

/// The largest whole number that JavaScript counts without gaps.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A status and a JSON body.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    pub fn error(status: u16, error: &str) -> Self {
        let body = format!("{{\"error\":\"{error}\"}}");
        Self { status, body }
    }

    pub fn upstream_error(status: u16) -> Self {
        let body = format!("{{\"error\":\"upstream_error\",\"status\":{status}}}");
        Self { status: 502, body }
    }

    pub fn accepted(batch: &Batch) -> Self {
        let body = format!("{{\"accepted\":{}}}", batch.events.len());
        Self { status: 202, body }
    }

    /// Names the fields that failed, never their values.
    fn invalid(issues: &[Issue]) -> Self {
        let issues: Vec<_> = issues
            .iter()
            .map(|issue| {
                format!(
                    "{{\"path\":\"{}\",\"code\":\"{}\"}}",
                    issue.path, issue.code
                )
            })
            .collect();
        let issues = issues.join(",");
        Self {
            status: 400,
            body: format!("{{\"error\":\"schema_validation_failed\",\"issues\":[{issues}]}}"),
        }
    }

    /// Names the class and the place. The value would leak what was refused.
    fn refused(hit: &tierc::Hit) -> Self {
        let (class, path) = (hit.class, &hit.path);
        Self {
            status: 422,
            body: format!(
                "{{\"error\":\"tier_c_content_rejected\",\"klass\":\"{class}\",\"path\":\"{path}\"}}"
            ),
        }
    }
}

/// The answer to a request that is not a JSON post to the ingest path.
pub fn route(
    method: &str,
    pathname: &str,
    path: Option<&str>,
    content_type: Option<&str>,
) -> Option<Reply> {
    if method == "GET" && pathname == "/" {
        return Some(Reply {
            status: 200,
            body: "{\"service\":\"decepticon-telemetry-gateway\",\"ok\":true}".into(),
        });
    }
    if pathname != path.unwrap_or(DEFAULT_PATH) {
        return Some(Reply::error(404, "not_found"));
    }
    if method != "POST" {
        return Some(Reply::error(405, "method_not_allowed"));
    }
    let is_json = content_type.is_some_and(|kind| kind.contains("application/json"));
    (!is_json).then(|| Reply::error(415, "unsupported_media_type"))
}

/// A decimal count that JavaScript holds exactly.
fn safe_count(text: &str) -> Option<f64> {
    let is_digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let count = text.parse().ok().filter(|_| is_digits)?;
    (count <= MAX_SAFE_INTEGER).then_some(count)
}

/// The number of bytes that a body may have. A wrong setting refuses every
/// body, and a declared length can only refuse one early.
pub fn body_limit(configured: Option<&str>, declared: Option<&str>) -> Result<f64, Reply> {
    let limit = configured.map_or(Some(DEFAULT_MAX_BODY), safe_count);
    let limit = limit
        .filter(|limit| *limit > 0.0)
        .ok_or_else(|| Reply::error(500, "invalid_body_limit"))?;
    let Some(declared) = declared else {
        return Ok(limit);
    };
    match safe_count(declared) {
        None => Err(Reply::error(400, "invalid_content_length")),
        Some(length) if length > limit => Err(Reply::error(413, "payload_too_large")),
        Some(_) => Ok(limit),
    }
}

/// The body read so far. Its bytes are counted before they are decoded.
#[derive(Default)]
pub struct Body {
    text: String,
    /// The start of a character whose other bytes are still to come.
    partial: Vec<u8>,
    received: usize,
    started: bool,
}

impl Body {
    /// Whether `size` more bytes stay within `limit`.
    pub fn has_room(&self, size: u32, limit: f64) -> bool {
        f64::from(size) <= limit - self.received as f64
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), Reply> {
        self.received += chunk.len();
        self.partial.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.partial) {
            Ok(text) => text,
            Err(error) if error.error_len().is_none() => {
                let valid = &self.partial[..error.valid_up_to()];
                std::str::from_utf8(valid).map_err(|_| unreadable())?
            }
            Err(_) => return Err(unreadable()),
        };
        let size = valid.len();
        // Only a byte order mark at the very start is dropped.
        let text = if self.started {
            valid
        } else {
            valid.strip_prefix('\u{feff}').unwrap_or(valid)
        };
        self.started |= size > 0;
        self.text.push_str(text);
        self.partial.drain(..size);
        Ok(())
    }

    pub fn finish(self) -> Result<String, Reply> {
        if self.partial.is_empty() {
            Ok(self.text)
        } else {
            Err(unreadable())
        }
    }
}

pub fn unreadable() -> Reply {
    Reply::error(400, "unreadable_body")
}

/// Checks a body and gives the batch that may be forwarded.
pub fn examine(body: &str) -> Result<Batch, Reply> {
    let document = json::parse(body).map_err(|_| Reply::error(400, "invalid_json"))?;
    let batch = Batch::check(document).map_err(|issues| Reply::invalid(&issues))?;
    match tierc::scan(&batch.events) {
        Some(hit) => Err(Reply::refused(&hit)),
        None => Ok(batch),
    }
}
