use serde_json::{Value, json};

use super::client::QuantumClient;

pub(crate) async fn blue_get(
    client: &QuantumClient,
    path: &str,
    monitor: bool,
    query: &[(&str, String)],
) -> Result<Value, String> {
    let (name, default) = if monitor {
        ("BLUE_MONITOR_URL", "http://127.0.0.1:18085")
    } else {
        ("BLUE_SENSOR_URL", "http://127.0.0.1:18081")
    };
    let base = std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let mut url = format!("{}{path}", base.trim_end_matches('/'));
    if !query.is_empty() {
        let encoded = query
            .iter()
            .map(|(key, value)| format!("{key}={}", urlencoding(value)))
            .collect::<Vec<_>>()
            .join("&");
        url.push('?');
        url.push_str(&encoded);
    }
    let payload = client.request_json(reqwest::Method::GET, &url).await?;
    if payload.is_object() {
        Ok(payload)
    } else {
        Err(format!(
            "Blue API returned a non-object response for {path}"
        ))
    }
}

pub(crate) async fn blue_body(
    client: &QuantumClient,
    reference: &str,
    max_bytes: usize,
) -> Result<Value, String> {
    let base = std::env::var("BLUE_SENSOR_URL").unwrap_or_else(|_| "http://127.0.0.1:18081".into());
    let url = format!("{}/bodies/{reference}", base.trim_end_matches('/'));
    let response = reqwest::get(&url)
        .await
        .map_err(|error| format!("Blue body read failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Blue body read failed: HTTP {}",
            response.status().as_u16()
        ));
    }
    let total = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Blue body read failed: {error}"))?;
    let limited = bytes.len() > max_bytes || total as usize > max_bytes;
    let preview = &bytes[..bytes.len().min(max_bytes)];
    let _ = client;
    Ok(json!({
        "ref": reference,
        "total_bytes": total,
        "preview_bytes": preview.len(),
        "preview_utf8": String::from_utf8_lossy(preview),
        "preview_limited": limited,
    }))
}

fn urlencoding(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
