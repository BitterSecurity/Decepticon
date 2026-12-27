//! Python's `urllib.request.urlopen`, over the port of httpx.

use std::collections::BTreeMap;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use crate::httpx::{Body, Client, Flavor, Options, Response, header_list};
use crate::python_object::{Py, error_text};
use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

pub(crate) struct Call<'a> {
    pub(crate) url: &'a str,
    /// A bearer token.
    pub(crate) key: Option<&'a str>,
    /// JSON text to post. Without it the call is a GET.
    pub(crate) body: Option<String>,
    pub(crate) seconds: u64,
}

fn check_scheme(url: &str) -> Result<(), Fail> {
    match url.split_once(':') {
        Some((scheme, _)) => match scheme.to_lowercase().as_str() {
            "http" | "https" => Ok(()),
            scheme => {
                let message = format!("unknown url type: {scheme}");
                Err(python_error("ConnectError", message))
            }
        },
        None => {
            let message = format!("unknown url type: {}", python_repr_str(url));
            Err(python_error("ValueError", message))
        }
    }
}

/// The reply, whatever its status. Python raises `HTTPError` unless it is 2xx.
pub(crate) async fn open(env: &BTreeMap<String, String>, call: Call<'_>) -> Result<Response, Fail> {
    check_scheme(call.url)?;
    let limit = Duration::from_secs(call.seconds);
    let options = Options {
        connect_timeout: limit,
        timeout: limit,
        verify: true,
        follow_redirects: true,
        flavor: Flavor::Sync,
    };
    let env = env
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()));
    let client = Client::with_env(options, env.collect())?;
    let mut headers = json!({"User-Agent": "Python-urllib/3.13", "Connection": "close"});
    if let Some(key) = call.key {
        headers["Authorization"] = Value::from(format!("Bearer {key}"));
    }
    let (method, body) = match call.body {
        Some(body) => ("POST", Body::Json(body)),
        None => ("GET", Body::Raw(Vec::new())),
    };
    let headers = header_list(&Py::from(&headers));
    client.request(method, call.url, headers, body).await
}

/// Python `str(error)`, with urllib's words for a failed connection.
pub(crate) fn failure(error: &Fail) -> String {
    let text = error_text(error);
    match error.kind() {
        "ConnectError" | "ConnectTimeout" => format!("<urlopen error {text}>"),
        "RemoteProtocolError" if text.starts_with("Server disconnected") => {
            "Remote end closed connection without response".into()
        }
        _ => text,
    }
}
