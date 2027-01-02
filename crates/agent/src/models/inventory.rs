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
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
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
    use std::{
        io::{ErrorKind, Read},
        net::TcpListener,
        process::{Command, Stdio},
        time::Instant,
    };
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

    #[tokio::test]
    async fn rejects_redirected_inventory() {
        let source = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = destination.local_addr().unwrap();
        let source_addr = source.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = source.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let size = socket.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..size]).starts_with("GET /v1/models"));
            socket.write_all(format!("HTTP/1.1 302 Found\r\nLocation: http://{target}/v1/models\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
        });
        let response = fetch_proxy_routes(&format!("http://{source_addr}/v1"), "test-key").await;
        server.await.unwrap();
        assert!(response.unwrap_err().contains("HTTP 302"));
        assert!(
            tokio::time::timeout(Duration::from_millis(200), destination.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn proxy_probe_child() {
        if std::env::var_os("DECEPTICON_INVENTORY_PROXY_PROBE").is_none() {
            return;
        }
        assert!(
            fetch_proxy_routes("http://203.0.113.1:9/v1", "test-key")
                .await
                .is_err()
        );
    }

    #[test]
    fn ignores_ambient_proxy_for_inventory() {
        let observer = TcpListener::bind("127.0.0.1:0").unwrap();
        observer.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", observer.local_addr().unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "model_inventory::tests::proxy_probe_child"])
            .env("DECEPTICON_INVENTORY_PROXY_PROBE", "1")
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env("all_proxy", &proxy)
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(13);
        loop {
            match observer.accept() {
                Ok(_) => {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("model inventory used an ambient HTTP proxy");
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => panic!("proxy observer failed: {error}"),
            }
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "isolated inventory probe failed");
                let mut output = String::new();
                child
                    .stdout
                    .take()
                    .unwrap()
                    .read_to_string(&mut output)
                    .unwrap();
                assert!(
                    output.contains("running 1 test"),
                    "isolated inventory probe did not run"
                );
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("isolated inventory probe timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
