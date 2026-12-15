use chrono::DateTime;
use reqwest::{Client, redirect::Policy};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

const ORIGIN: &str = "http://127.0.0.1:2025";
const MAX_BODY: usize = 65_536;
const MAX_STATE_BODY: usize = 1_048_576;

#[derive(Serialize)]
pub struct Connection {
    state: &'static str,
    detail: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub(crate) thread_id: String,
    pub(crate) assistant_id: String,
    pub(crate) updated_at: String,
    pub(crate) status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptMessage {
    role: &'static str,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    thread_id: String,
    checkpoint_id: Option<String>,
    messages: Vec<TranscriptMessage>,
    pending_nodes: Vec<String>,
    truncated: bool,
}

fn client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|_| "Could not initialize the local Quantum reader.".into())
}

async fn read_limit(mut response: reqwest::Response, limit: usize) -> Result<Value, String> {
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
        if chunk.len() > limit - body.len() {
            return Err("Local Quantum response is too large.".into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "Local Quantum returned invalid JSON.".into())
}

async fn read(response: reqwest::Response) -> Result<Value, String> {
    read_limit(response, MAX_BODY).await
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

fn scoped(value: &Value, engagement: &str, workspace: &str) -> bool {
    value.get("engagement_name").and_then(Value::as_str) == Some(engagement)
        && value.get("workspace_path").and_then(Value::as_str) == Some(workspace)
}

fn shorten(text: &str) -> (String, bool) {
    let mut chars = text.chars();
    let visible = chars.by_ref().take(8192).collect();
    (visible, chars.next().is_some())
}

fn message_text(content: &Value) -> Option<(String, bool)> {
    if let Some(text) = content.as_str() {
        return Some(shorten(text));
    }
    let blocks = content.as_array()?;
    let text = blocks
        .iter()
        .filter_map(|block| {
            (block.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| block.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(shorten(&text))
}

fn parse_transcript(
    value: Value,
    thread_id: &str,
    engagement: &str,
    workspace: &str,
) -> Result<Transcript, String> {
    let values = value
        .get("values")
        .and_then(Value::as_object)
        .ok_or("Local Quantum returned no checkpoint values.")?;
    for (key, expected) in [
        ("engagement_name", engagement),
        ("workspace_path", workspace),
    ] {
        if values
            .get(key)
            .is_some_and(|actual| actual.as_str() != Some(expected))
        {
            return Err("Checkpoint belongs to a different scope.".into());
        }
    }
    let empty = Vec::new();
    let raw = match values.get("messages") {
        None => &empty,
        Some(Value::Array(messages)) => messages,
        _ => return Err("Local Quantum returned an invalid message list.".into()),
    };
    let mut truncated = raw.len() > 200;
    let messages = raw
        .iter()
        .rev()
        .take(200)
        .rev()
        .filter_map(|row| {
            let role = match row.get("type").and_then(Value::as_str) {
                Some("human") => "human",
                Some("ai") => "ai",
                _ => return None,
            };
            let (text, shortened) = message_text(row.get("content")?)?;
            truncated |= shortened;
            (!text.trim().is_empty()).then_some(TranscriptMessage { role, text })
        })
        .collect();
    let pending_nodes = value
        .get("next")
        .and_then(Value::as_array)
        .ok_or("Local Quantum returned no next-node list.")?
        .iter()
        .map(|node| {
            node.as_str()
                .filter(|text| text.len() <= 128)
                .map(String::from)
                .ok_or_else(|| "Local Quantum returned an invalid next node.".into())
        })
        .collect::<Result<Vec<_>, String>>()?;
    if pending_nodes.len() > 32 {
        return Err("Local Quantum returned too many next nodes.".into());
    }
    let checkpoint_id = value
        .get("checkpoint_id")
        .and_then(Value::as_str)
        .map(String::from);
    if checkpoint_id.as_ref().is_some_and(|id| id.len() > 128) {
        return Err("Local Quantum returned an invalid checkpoint ID.".into());
    }
    Ok(Transcript {
        thread_id: thread_id.into(),
        checkpoint_id,
        messages,
        pending_nodes,
        truncated,
    })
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

#[tauri::command]
pub async fn quantum_transcript(
    thread_id: String,
    engagement: String,
    legacy: bool,
) -> Result<Transcript, String> {
    if Uuid::parse_str(&thread_id).is_err() || !valid_engagement(&engagement) {
        return Err("Choose a valid scoped session.".into());
    }
    let workspace = if legacy {
        format!("/workspace/{engagement}")
    } else {
        "/workspace".into()
    };
    let client = client()?;
    check_protocol(&client).await?;
    let record = read(
        client
            .get(format!("{ORIGIN}/threads/{thread_id}"))
            .send()
            .await
            .map_err(|_| "Local Quantum thread read failed.")?,
    )
    .await?;
    if record.get("thread_id").and_then(Value::as_str) != Some(&thread_id)
        || !record
            .get("metadata")
            .is_some_and(|metadata| scoped(metadata, &engagement, &workspace))
    {
        return Err("Local Quantum returned a session outside this scope.".into());
    }
    let response = client
        .get(format!("{ORIGIN}/threads/{thread_id}/state"))
        .send()
        .await
        .map_err(|_| "Local Quantum checkpoint read failed.")?;
    parse_transcript(
        read_limit(response, MAX_STATE_BODY).await?,
        &thread_id,
        &engagement,
        &workspace,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_keeps_only_scoped_conversation_text() {
        let state = json!({"values":{"engagement_name":"review","workspace_path":"/workspace","messages":[
            {"type":"human","content":"Check the scope"},
            {"type":"tool","content":"secret tool output"},
            {"type":"ai","content":[{"type":"text","text":"In scope"},{"type":"image","data":"private"}]}
        ]},"next":["decepticon"],"checkpoint_id":"checkpoint-1"});
        let result = parse_transcript(state, "thread-1", "review", "/workspace").unwrap();
        assert_eq!(result.messages.len(), 2);
        assert_eq!(result.messages[1].text, "In scope");
        assert_eq!(result.pending_nodes, ["decepticon"]);
    }

    #[test]
    fn transcript_rejects_checkpoint_from_another_engagement() {
        let state = json!({"values":{"engagement_name":"other","workspace_path":"/workspace","messages":[]},"next":[]});
        assert!(parse_transcript(state, "thread-1", "review", "/workspace").is_err());
    }

    #[test]
    fn empty_thread_has_no_conversation_text() {
        let state = json!({"values":{},"next":[],"checkpoint_id":null});
        let result = parse_transcript(state, "thread-1", "review", "/workspace").unwrap();
        assert!(result.messages.is_empty());
        assert!(!result.truncated);
    }
}
