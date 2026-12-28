//! Graph registration lookup.

use std::time::Duration;

use serde_json::{Value, json};

use crate::error::Result;
use crate::host::Host;
use crate::http::{Request, Response};
use crate::signal::AbortSignal;

pub async fn search_assistants(
    host: &Host,
    assistant: &str,
    limit: u32,
    api_url: &str,
) -> Result<Response> {
    let request = Request::post(format!("{api_url}/assistants/search"))
        .json(&json!({ "graph_id": assistant, "limit": limit }));
    host.fetch_api(
        request,
        api_url,
        &AbortSignal::timeout(Duration::from_secs(10)),
    )
    .await
}

pub fn lists_graph(rows: &[Value], assistant: &str) -> bool {
    rows.iter().any(|row| row["graph_id"] == assistant)
}

/// Whether the server registers a graph. The server's graph set is closed, so
/// callers must not switch modes on `false`.
pub async fn assistant_graph_registered(
    host: &Host,
    assistant: &str,
    api_url: &str,
) -> Result<bool> {
    let response = search_assistants(host, assistant, 10, api_url).await?;
    if !response.ok() {
        return Ok(false);
    }
    let result = response.json().await?;
    Ok(result
        .as_array()
        .is_some_and(|rows| lists_graph(rows, assistant)))
}
