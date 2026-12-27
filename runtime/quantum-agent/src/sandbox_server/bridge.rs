//! Carries one request from standard input to the workload's own daemon.
//!
//! There is no setting for another address, and no proxy or redirect is
//! followed.

use std::io::Read;
use std::time::Duration;

use reqwest::{Client, Method, redirect::Policy};
use serde_json::{Value, json};

use crate::python_json::{dumps_ascii, loads_bytes, loads_finite};

const DAEMON: &str = "http://127.0.0.1:9999";
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_DOWNLOAD_BYTES: usize = 24 * 1024 * 1024;
const MAX_TIMEOUT: f64 = 3600.0;
const HEALTH: &str = "/healthz";
const DOWNLOAD: &str = "/download_files";
const PATHS: [&str; 11] = [
    HEALTH,
    "/execute",
    "/upload_files",
    DOWNLOAD,
    "/execute_tmux_async",
    "/start_background",
    "/poll_completion",
    "/kill_session",
    "/read_session_log_diff",
    "/reset_session_log_offset",
    "/session_log_path",
];

struct Exchange {
    path: &'static str,
    timeout: Duration,
    body: String,
}

impl Exchange {
    fn parse(message: &Value) -> Result<Self, String> {
        let requested = message.get("path").and_then(Value::as_str);
        let path = PATHS
            .into_iter()
            .find(|path| Some(*path) == requested)
            .ok_or("unsupported session operation")?;
        let timeout = message.get("timeout").map_or(Some(120.0), Value::as_f64);
        let timeout = timeout
            .filter(|seconds| *seconds > 0.0 && *seconds <= MAX_TIMEOUT)
            .ok_or("invalid session timeout")?;
        let body = dumps_ascii(message.get("body").unwrap_or(&json!({})));
        if body.len() > MAX_MESSAGE_BYTES {
            return Err("session request too large".into());
        }
        Ok(Self {
            path,
            timeout: Duration::from_secs_f64(timeout),
            body,
        })
    }

    async fn send(self, daemon: &str, token: Option<&[u8]>) -> Result<Value, String> {
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(self.timeout)
            .read_timeout(self.timeout)
            .build()
            .map_err(|error| error.to_string())?;
        let method = if self.path == HEALTH {
            Method::GET
        } else {
            Method::POST
        };
        let mut request = client
            .request(method.clone(), format!("{daemon}{}", self.path))
            .header("Content-Type", "application/json");
        if let Some(token) = token {
            let bearer = [b"Bearer ", token].concat();
            request = request.header("Authorization", bearer);
        }
        if method == Method::POST {
            request = request.body(self.body);
        }
        let limit = if self.path == DOWNLOAD {
            MAX_DOWNLOAD_BYTES
        } else {
            MAX_MESSAGE_BYTES
        };
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let raw = read_limited(response, limit).await?;
        let body = loads_bytes(&raw).map_err(|error| error.to_string())?;
        Ok(json!({"status": status, "body": body}))
    }
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        raw.extend_from_slice(&chunk);
        if raw.len() > limit {
            return Err("session response too large".into());
        }
    }
    Ok(raw)
}

async fn exchange(input: impl Read, daemon: &str, token: Option<&[u8]>) -> Result<String, String> {
    let mut raw = Vec::new();
    input
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err("session request too large".into());
    }
    let text = String::from_utf8(raw).map_err(|error| error.to_string())?;
    let message = loads_finite(&text).map_err(|error| error.to_string())?;
    if !message.is_object() {
        return Err("session request must be an object".into());
    }
    let reply = Exchange::parse(&message)?.send(daemon, token).await?;
    Ok(dumps_ascii(&reply))
}

/// Performs the request in `input` and returns the daemon's status and body as
/// one line of JSON.
pub async fn bridge(input: impl Read) -> Result<String, String> {
    use std::os::unix::ffi::OsStringExt;
    let token = std::env::var_os("SANDBOX_TOKEN")
        .map(OsStringExt::into_vec)
        .filter(|token| !token.is_empty());
    exchange(input, DAEMON, token.as_deref()).await
}

#[cfg(test)]
mod tests;
