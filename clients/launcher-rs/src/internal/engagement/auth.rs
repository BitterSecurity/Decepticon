//! The token of the local agent API.

use std::net::IpAddr;

use reqwest::Url;

use crate::internal::config;
use crate::internal::platform::http::Request;

pub const API_TOKEN_ENV: &str = "DECEPTICON_QUANTUM_API_TOKEN";

/// Adds the token of the installation to a request, but only to one for this
/// machine. A command that starts nothing finds the token in `.env`.
pub(super) fn with_api_token(request: Request) -> Request {
    if !is_local(request.url()) {
        return request;
    }
    let token = match std::env::var_os(API_TOKEN_ENV) {
        Some(token) => token.to_string_lossy().into_owned(),
        None => config::load_env(config::env_path())
            .map(|saved| config::get(&saved, API_TOKEN_ENV, ""))
            .unwrap_or_default(),
    };
    match token.trim() {
        "" => request,
        token => request.header("x-api-key", token),
    }
}

fn is_local(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let address = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = |address: IpAddr| address.to_canonical().is_loopback();
    matches!(url.scheme(), "http" | "https")
        && (host == "localhost" || address.parse().is_ok_and(loopback))
}
