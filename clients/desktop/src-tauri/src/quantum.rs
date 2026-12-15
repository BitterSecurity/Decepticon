use chrono::DateTime;
use reqwest::{Client, redirect::Policy};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

const ORIGIN: &str = "http://127.0.0.1:2025";
const MAX_BODY: usize = 65_536;

#[derive(Serialize)]
pub struct Connection {
    state: &'static str,
    detail: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    thread_id: String,
    assistant_id: String,
    updated_at: String,
    status: String,
}

fn client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|_| "Could not initialize the local Quantum reader.".into())
}

async fn read(mut response: reqwest::Response) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(format!(
            "Local Quantum returned HTTP {}.",
            response.status()
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Local Quantum response failed.")?
    {
        if chunk.len() > MAX_BODY - body.len() {
            return Err("Local Quantum response is too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "Local Quantum returned invalid JSON.".into())
}

fn protocol(value: &Value) -> bool {
    value.get("schemaVersion").and_then(Value::as_u64) == Some(1)
        && value.get("runtime").and_then(Value::as_str) == Some("quantum-rust")
}

async fn check_protocol(client: &Client) -> Result<(), String> {
    let response = client
        .get(format!("{ORIGIN}/_decepticon/local/protocol"))
        .send()
        .await
        .map_err(|_| "Local Rust Quantum API is unavailable.")?;
    if protocol(&read(response).await?) {
        Ok(())
    } else {
        Err("The local service has another protocol.".into())
    }
}

#[tauri::command]
pub async fn quantum_status() -> Connection {
    let result = async {
        let client = client()?;
        check_protocol(&client).await
    }
    .await;
    match result {
        Ok(()) => Connection {
            state: "available",
            detail: "Rust Quantum API responds on this device. Service ownership is not verified.",
        },
        Err(_) => Connection {
            state: "unavailable",
            detail: "Start the local Rust Quantum API to read sessions.",
        },
    }
}

fn valid_engagement(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn parse_sessions(value: Value, engagement: &str, workspace: &str) -> Result<Vec<Session>, String> {
    let rows = value
        .as_array()
        .ok_or("Local Quantum returned an invalid session page.")?;
    if rows.len() > 20 {
        return Err("Local Quantum returned an invalid session page.".into());
    }
    let mut seen = HashSet::new();
    rows.iter()
        .map(|row| {
            let metadata = row
                .get("metadata")
                .ok_or("Local Quantum returned a session without scope.")?;
            if metadata.get("engagement_name").and_then(Value::as_str) != Some(engagement)
                || metadata.get("workspace_path").and_then(Value::as_str) != Some(workspace)
            {
                return Err("Local Quantum returned a session outside this scope.".into());
            }
            let id = row
                .get("thread_id")
                .and_then(Value::as_str)
                .ok_or("Local Quantum returned an invalid thread ID.")?;
            let updated = row
                .get("updated_at")
                .and_then(Value::as_str)
                .ok_or("Local Quantum returned an invalid update time.")?;
            if Uuid::parse_str(id).is_err()
                || !seen.insert(id)
                || DateTime::parse_from_rfc3339(updated).is_err()
            {
                return Err("Local Quantum returned an invalid session identity or time.".into());
            }
            let assistant = metadata
                .get("assistantId")
                .or_else(|| metadata.get("decepticon_assistant"))
                .and_then(Value::as_str)
                .ok_or("Local Quantum returned no supported assistant.")?;
            if !matches!(
                assistant,
                "decepticon" | "soundwave" | "autohunt" | "autobot"
            ) {
                return Err("Local Quantum returned no supported assistant.".into());
            }
            let status = row
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if !matches!(
                status,
                "idle" | "busy" | "interrupted" | "error" | "unknown"
            ) {
                return Err("Local Quantum returned an invalid session status.".into());
            }
            Ok(Session {
                thread_id: id.to_owned(),
                assistant_id: assistant.to_owned(),
                updated_at: updated.to_owned(),
                status: status.to_owned(),
            })
        })
        .collect()
}

#[tauri::command]
pub async fn quantum_sessions(engagement: String, legacy: bool) -> Result<Vec<Session>, String> {
    if !valid_engagement(&engagement) {
        return Err("Enter a valid engagement name.".into());
    }
    let workspace = if legacy {
        format!("/workspace/{engagement}")
    } else {
        "/workspace".into()
    };
    let client = client()?;
    check_protocol(&client).await?;
    let response = client
        .post(format!("{ORIGIN}/threads/search"))
        .json(&json!({
            "metadata": { "engagement_name": engagement, "workspace_path": workspace },
            "sort_by": "updated_at", "sort_order": "desc", "limit": 20, "offset": 0
        }))
        .send()
        .await
        .map_err(|_| "Local Quantum session search failed.")?;
    parse_sessions(read(response).await?, &engagement, &workspace)
}
