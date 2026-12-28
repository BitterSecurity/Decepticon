//! Server-side validation of a scope document.

use std::time::Duration;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::signal::AbortSignal;
use crate::utils::sha256_hex;

pub const MAX_ROE_BYTES: usize = 1024 * 1024;

/// Validate the exact bytes and return their digest. A redirect is refused, so
/// the scope never reaches another server.
pub async fn validate_roe(host: &Host, raw: &[u8]) -> Result<String> {
    if raw.len() > MAX_ROE_BYTES {
        return Err(Error::new("RoE exceeds the 1 MiB limit."));
    }
    let api_url = host.env.api_url();
    let mut request = Request::post(format!("{api_url}/_decepticon/roe/validate"))
        .header("content-type", "application/json");
    request.body = Some(raw.to_vec());
    let response = host
        .fetch_api(
            request,
            &api_url,
            &AbortSignal::timeout(Duration::from_secs(10)),
        )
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
