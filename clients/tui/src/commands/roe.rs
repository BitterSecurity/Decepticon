//! Server-side validation of a scope document.

use std::time::Duration;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::{Redirect, Request};
use crate::signal::AbortSignal;
use crate::utils::sha256_hex;

pub const MAX_ROE_BYTES: usize = 1024 * 1024;

/// Validate the exact bytes and return their digest. A redirect is refused, so
/// the scope never reaches another server.
pub async fn validate_roe(host: &Host, raw: &[u8]) -> Result<String> {
    if raw.len() > MAX_ROE_BYTES {
        return Err(Error::new("RoE exceeds the 1 MiB limit."));
    }
    let mut request = Request::post(format!("{}/_decepticon/roe/validate", host.env.api_url()))
        .header("content-type", "application/json")
        .redirect(Redirect::Manual);
    request.body = Some(raw.to_vec());
    let response = host
        .http
        .fetch(request, &AbortSignal::timeout(Duration::from_secs(10)))
        .await?;
    if !response.ok() {
        return Err(Error::new(format!(
            "RoE validation failed ({}). Check the scope document and server version.",
            response.status()
        )));
    }
    let result = response.json().await?;
    let digest = sha256_hex(raw);
    if result["sha256"] != digest || !result["engagement_name"].is_string() {
        return Err(Error::new(
            "RoE validation response does not match the submitted bytes.",
        ));
    }
    Ok(digest)
}
