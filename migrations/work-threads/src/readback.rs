//! Read-only, authenticated visibility check for an explicitly supplied API Thread.
//!
//! A visible Thread is only a candidate. The WorkStore source never created an
//! API Thread record, so this module cannot establish correspondence or move data.

use std::{io::Read, net::IpAddr, path::Path, time::Duration};

use reqwest::{StatusCode, Url, blocking::Client, redirect::Policy};
use serde::Serialize;
use serde_json::Value;

use crate::{InventoryError, Result, canonical_uuid, invalid, inventory, verify_unchanged};

const MAX_TOKEN_BYTES: u64 = 16 * 1024;
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadAccess {
    Readable,
    Unauthorized,
    Forbidden,
    NotVisibleOrMissing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StateAccess {
    NotQueried,
    CheckpointVisible,
    NoCheckpointVisible,
    Unauthorized,
    Forbidden,
    NotVisibleOrMissing,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ReadbackReport {
    pub source_set_sha256: String,
    pub work_id: String,
    /// A URL is an address, not a cryptographically established server identity.
    pub api_origin: String,
    pub target_thread_id: String,
    pub thread_access: ThreadAccess,
    pub state_access: StateAccess,
    pub api_thread_mapping: &'static str,
    pub account_isolation: &'static str,
}

fn checked_origin(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| invalid("invalid API origin"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(invalid(
            "API origin must have no credentials, path, query or fragment",
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| invalid("API origin has no host"))?;
    let address_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let loopback = host.eq_ignore_ascii_case("localhost")
        || address_host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(invalid("API origin requires HTTPS or loopback HTTP"));
    }
    Ok(url)
}

fn token_from_file(path: &Path) -> Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_TOKEN_BYTES {
        return Err(invalid("API token file must be a small regular file"));
    }
    let value = std::fs::read_to_string(path)?;
    if value.len() as u64 > MAX_TOKEN_BYTES {
        return Err(invalid("API token file is too large"));
    }
    let token = value.trim_end_matches(['\r', '\n']);
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(invalid("API token file contains an invalid token"));
    }
    Ok(token.to_owned())
}

fn endpoint(origin: &Url, thread_id: &str, state: bool) -> Url {
    let mut url = origin.clone();
    url.set_path(&format!(
        "/threads/{thread_id}{}",
        if state { "/state" } else { "" }
    ));
    url
}

enum Reply {
    Json(Value),
    Unauthorized,
    Forbidden,
    NotVisibleOrMissing,
}

fn get(client: &Client, url: Url, token: &str) -> Result<Reply> {
    let response = client
        .get(url)
        .header("x-api-key", token)
        .send()
        .map_err(|error| invalid(format!("API request failed: {error}")))?;
    match response.status() {
        StatusCode::UNAUTHORIZED => return Ok(Reply::Unauthorized),
        StatusCode::FORBIDDEN => return Ok(Reply::Forbidden),
        StatusCode::NOT_FOUND => return Ok(Reply::NotVisibleOrMissing),
        StatusCode::OK => {}
        status => return Err(invalid(format!("unexpected API status: {status}"))),
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(InventoryError::Io)?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(invalid("API response exceeds the size limit"));
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("API response is not valid JSON"))?;
    Ok(Reply::Json(value))
}

fn checked_checkpoint_ref(value: Option<&Value>, thread_id: &str) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(reference)) => {
            if reference.get("thread_id").and_then(Value::as_str) != Some(thread_id) {
                return Err(invalid(
                    "API state checkpoint belongs to a different Thread",
                ));
            }
            let id = reference
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| invalid("API state has an invalid checkpoint ID"))?;
            Ok(Some(id.to_owned()))
        }
        _ => Err(invalid("API state has an invalid checkpoint reference")),
    }
}

fn checked_top_id(value: Option<&Value>) -> Result<Option<&str>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.trim().is_empty() => Ok(Some(id)),
        _ => Err(invalid("API state has an invalid checkpoint ID")),
    }
}

fn checked_state(value: &Value, thread_id: &str) -> Result<StateAccess> {
    let state = value
        .as_object()
        .ok_or_else(|| invalid("API state is not an object"))?;
    if !state.get("values").is_some_and(Value::is_object)
        || !state.get("next").is_some_and(Value::is_array)
        || !state.get("tasks").is_some_and(Value::is_array)
        || !state.contains_key("checkpoint")
        || !state.contains_key("checkpoint_id")
        || !state.contains_key("parent_checkpoint")
        || !state.contains_key("parent_checkpoint_id")
    {
        return Err(invalid("API state is incomplete"));
    }
    let current = checked_checkpoint_ref(state.get("checkpoint"), thread_id)?;
    let current_top = checked_top_id(state.get("checkpoint_id"))?;
    let parent = checked_checkpoint_ref(state.get("parent_checkpoint"), thread_id)?;
    let parent_top = checked_top_id(state.get("parent_checkpoint_id"))?;
    if current.as_deref() != current_top || parent.as_deref() != parent_top {
        return Err(invalid("API state checkpoint IDs disagree"));
    }
    Ok(if current.is_some() {
        StateAccess::CheckpointVisible
    } else {
        // The pinned server also emits this shape when a graph is not
        // registered. It cannot prove that a conversation has no data.
        StateAccess::NoCheckpointVisible
    })
}

/// Check one explicitly supplied Work ID and API Thread UUID with the caller's
/// API token. The output is never a migration receipt or an account proof.
pub fn readback(
    source: &Path,
    work_id: &str,
    target_thread_id: &str,
    api_origin: &str,
    token_file: &Path,
) -> Result<ReadbackReport> {
    let inventory = inventory(source)?;
    if inventory.source_needs_review {
        return Err(invalid("source has unresolved rows or integrity findings"));
    }
    if !inventory.works.iter().any(|work| work.work_id == work_id) {
        return Err(invalid("source Work ID was not found"));
    }
    canonical_uuid(target_thread_id, "target API Thread ID")?;
    let origin = checked_origin(api_origin)?;
    let token = token_from_file(token_file)?;
    let result = (|| {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| invalid(format!("API client setup failed: {error}")))?;
        let (thread_access, state_access) =
            match get(&client, endpoint(&origin, target_thread_id, false), &token)? {
                Reply::Unauthorized => (ThreadAccess::Unauthorized, StateAccess::NotQueried),
                Reply::Forbidden => (ThreadAccess::Forbidden, StateAccess::NotQueried),
                Reply::NotVisibleOrMissing => {
                    (ThreadAccess::NotVisibleOrMissing, StateAccess::NotQueried)
                }
                Reply::Json(thread) => {
                    if thread.get("thread_id").and_then(Value::as_str) != Some(target_thread_id)
                        || !thread.get("metadata").is_some_and(Value::is_object)
                        || !thread.get("created_at").is_some_and(Value::is_string)
                        || !thread.get("updated_at").is_some_and(Value::is_string)
                    {
                        return Err(invalid("API returned an invalid Thread record"));
                    }
                    let state =
                        match get(&client, endpoint(&origin, target_thread_id, true), &token)? {
                            Reply::Json(state) => checked_state(&state, target_thread_id)?,
                            Reply::Unauthorized => StateAccess::Unauthorized,
                            Reply::Forbidden => StateAccess::Forbidden,
                            Reply::NotVisibleOrMissing => StateAccess::NotVisibleOrMissing,
                        };
                    (ThreadAccess::Readable, state)
                }
            };
        Ok(ReadbackReport {
            source_set_sha256: inventory.source.source_set_sha256.clone(),
            work_id: work_id.to_owned(),
            api_origin: origin.to_string(),
            target_thread_id: target_thread_id.to_owned(),
            thread_access,
            state_access,
            api_thread_mapping: "unverified",
            account_isolation: "unverified",
        })
    })();
    // Even an unavailable API must not hide a source mutation during the check.
    verify_unchanged(source, &inventory.source)?;
    result
}

#[cfg(test)]
mod tests {
    use super::checked_origin;

    #[test]
    fn only_encrypted_or_loopback_origins_are_accepted() {
        for origin in [
            "http://localhost:2024",
            "http://127.0.0.1:2024",
            "http://[::1]:2024",
            "https://example.com",
        ] {
            assert!(checked_origin(origin).is_ok(), "{origin}");
        }
        for origin in [
            "http://example.com",
            "http://192.0.2.1:2024",
            "file:///tmp/api",
            "https://example.com/path",
        ] {
            assert!(checked_origin(origin).is_err(), "{origin}");
        }
    }
}
