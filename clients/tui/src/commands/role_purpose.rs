//! The server's authoritative purpose of an assistant.

use std::time::Duration;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::js;
use crate::signal::AbortSignal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RolePurpose {
    Execution,
    Planning,
    Observation,
    Intake,
}

impl RolePurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Execution => "execution",
            Self::Planning => "planning",
            Self::Observation => "observation",
            Self::Intake => "intake",
        }
    }
}

pub async fn role_purpose(host: &Host, assistant: &str, api_url: &str) -> Result<RolePurpose> {
    let role = js::encode_uri_component(assistant);
    let request = Request::get(format!("{api_url}/_decepticon/roles/{role}/purpose"));
    let response = host
        .fetch_api(
            request,
            api_url,
            &AbortSignal::timeout(Duration::from_secs(10)),
        )
        .await?;
    if !response.ok() {
        let status = response.status();
        return Err(Error::new(format!(
            "Cannot verify assistant purpose ({status}). Update the server before running this assistant."
        )));
    }
    let result = response.json().await?;
    if result["role"] != assistant || result.get("purpose").is_none() {
        return Err(Error::new("Invalid assistant purpose response."));
    }
    let known = [
        RolePurpose::Execution,
        RolePurpose::Planning,
        RolePurpose::Observation,
        RolePurpose::Intake,
    ];
    known
        .into_iter()
        .find(|purpose| result["purpose"] == purpose.as_str())
        .ok_or_else(|| Error::new("Unknown assistant purpose; execution is blocked."))
}
