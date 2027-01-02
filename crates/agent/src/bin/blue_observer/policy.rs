//! The restricted build has no executable action type. Reject unknown requests before I/O.
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
pub enum Read {
    Status,
    Sources { limit: u8 },
    Incidents { limit: u8 },
    Events { after: u64, limit: u8 },
}

pub enum Allowed {
    Health,
    RedStatus,
    Blue(Read),
}

pub const DENIED: &str = "Observation only. Execution and changes are disabled.";

fn number(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

pub fn authorize(method: &str, path: &str, query: Option<&str>) -> Option<Allowed> {
    if method != "GET" {
        return None;
    }
    let (mut after, mut limit) = (None, None);
    if let Some(raw) = query {
        for part in raw.split('&') {
            let (key, value) = part.split_once('=')?;
            match key {
                "after" if after.is_none() => after = Some(number(value)?),
                "limit" if limit.is_none() => {
                    let count = u8::try_from(number(value)?).ok()?;
                    if !(1..=100).contains(&count) {
                        return None;
                    }
                    limit = Some(count);
                }
                _ => return None,
            }
        }
    }
    let limit = limit.unwrap_or(20);
    match path {
        "/health" if query.is_none() => Some(Allowed::Health),
        "/red/status" if query.is_none() => Some(Allowed::RedStatus),
        "/blue/status" if query.is_none() => Some(Allowed::Blue(Read::Status)),
        "/blue/sources" if after.is_none() => Some(Allowed::Blue(Read::Sources { limit })),
        "/blue/incidents" if after.is_none() => Some(Allowed::Blue(Read::Incidents { limit })),
        "/blue/events" => Some(Allowed::Blue(Read::Events {
            after: after.unwrap_or(0),
            limit,
        })),
        _ => None,
    }
}

pub async fn report(allowed: Allowed) -> Result<Value, &'static str> {
    match allowed {
        Allowed::Health => Ok(json!({"mode":"observation_only", "execution_enabled":false})),
        Allowed::RedStatus => {
            Ok(json!({"mode":"red", "execution_enabled":false, "resume_enabled":false}))
        }
        Allowed::Blue(read) => crate::blue::observe(read).await,
    }
}
