//! Bounded, authenticated LiteLLM route discovery for Quantum startup.

use std::collections::BTreeSet;
use std::time::Duration;

const MAX_RESPONSE: usize = 1024 * 1024;

fn parse_routes(bytes: &[u8]) -> Result<BTreeSet<String>, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| "LiteLLM model inventory is invalid JSON".to_string())?;
    let data = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or("LiteLLM model inventory has no data array")?;
    if data.len() > 1024 {
        return Err("LiteLLM model inventory has too many routes".into());
    }
    let mut routes = BTreeSet::new();
    for item in data {
        let id = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
            .ok_or("LiteLLM model inventory has an invalid route")?;
        routes.insert(id.to_owned());
    }
    if routes.is_empty() {
        return Err("LiteLLM model inventory is empty".into());
    }
    Ok(routes)
}

pub async fn fetch_proxy_routes(base_url: &str, key: &str) -> Result<BTreeSet<String>, String> {
    let mut url = reqwest::Url::parse(base_url)
        .map_err(|_| "Quantum model base URL is invalid".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Quantum model base URL is invalid".into());
    }
    url.path_segments_mut()
        .map_err(|_| "Quantum model base URL is invalid".to_string())?
        .pop_if_empty()
        .push("models");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "LiteLLM model inventory client is unavailable".to_string())?;
    let mut response = client
        .get(url)
        .bearer_auth(key.trim())
        .send()
        .await
        .map_err(|_| "LiteLLM model inventory request failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "LiteLLM model inventory returned HTTP {}",
            response.status()
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "LiteLLM model inventory response failed")?
    {
        if body.len() + chunk.len() > MAX_RESPONSE {
            return Err("LiteLLM model inventory is too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    parse_routes(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn rejects_bad_and_empty_inventories() {
        assert!(parse_routes(br#"{"data":[]}"#).is_err());
        assert!(parse_routes(br#"{"data":[{"id":""}]}"#).is_err());
        assert!(
            parse_routes(br#"{"data":[{"id":"openai/gpt-5.5"}]}"#)
                .unwrap()
                .contains("openai/gpt-5.5")
        );
    }

    #[tokio::test]
    async fn fetches_registered_aliases_with_proxy_key() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("connection");
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut chunk = [0_u8; 1024];
                let size = stream.read(&mut chunk).await.expect("request");
                assert!(size > 0 && request.len() + size <= 4096);
                request.extend_from_slice(&chunk[..size]);
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.starts_with("GET /v1/models HTTP/1.1"));
            assert!(
                text.to_ascii_lowercase()
                    .contains("authorization: bearer test-key")
            );
            let body = r#"{"data":[{"id":"openai/gpt-5.5"},{"id":"anthropic/claude-opus-4-8"}]}"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .expect("response");
        });
        let routes = fetch_proxy_routes(&format!("http://{address}/v1"), "test-key")
            .await
            .expect("routes");
        server.await.expect("server");
        assert!(routes.contains("openai/gpt-5.5"));
        assert!(routes.contains("anthropic/claude-opus-4-8"));
    }
}
