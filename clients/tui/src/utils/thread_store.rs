//! Saved conversations, scoped to the current engagement and workspace.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::api::ThreadSearch;
use crate::error::{Error, Result};
use crate::host::Host;
use crate::js;
use crate::signal::AbortSignal;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadEntry {
    pub thread_id: String,
    pub assistant_id: String,
    pub last_used: String,
    pub title: String,
    pub engagement_name: Option<String>,
    pub workspace_path: Option<String>,
    pub legacy_metadata: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadScope {
    #[default]
    Current,
    All,
    Legacy,
}

impl ThreadScope {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "current" => Some(Self::Current),
            "all" => Some(Self::All),
            "legacy" => Some(Self::Legacy),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::All => "all",
            Self::Legacy => "legacy",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ThreadListOptions {
    pub scope: ThreadScope,
    /// One page of this size instead of every page.
    pub limit: Option<usize>,
    pub offset: usize,
    pub assistant_id: Option<String>,
}

fn scope_error(message: &str) -> Error {
    Error::named("SessionScopeError", message)
}

fn entry(thread: &Value) -> ThreadEntry {
    let metadata = &thread["metadata"];
    let text = |name: &str| metadata[name].as_str().map(String::from);
    let thread_id = js::string(&thread["thread_id"]);
    let engagement_name = text("engagement_name");
    ThreadEntry {
        assistant_id: text("assistantId")
            .or_else(|| text("decepticon_assistant"))
            .unwrap_or_default(),
        title: text("title").unwrap_or_else(|| format!("Session {}", js::slice(&thread_id, 0, 8))),
        last_used: js::string(&thread["updated_at"]),
        workspace_path: text("workspace_path"),
        legacy_metadata: engagement_name.is_none(),
        engagement_name,
        thread_id,
    }
}

pub fn thread_metadata(host: &Host, assistant: &str, title: &str, workspace: &str) -> Value {
    json!({
        "assistantId": assistant,
        "title": js::slice(title, 0, 100),
        "lastUsed": js::iso_now(),
        "engagement_name": host.env.text("DECEPTICON_ENGAGEMENT"),
        "workspace_path": workspace,
    })
}

pub async fn save_thread(
    host: &Host,
    id: &str,
    assistant: &str,
    title: &str,
    workspace: &str,
) -> Result<()> {
    let metadata = thread_metadata(host, assistant, title, workspace);
    host.threads().update_thread(id, metadata).await.map(drop)
}

pub async fn touch_thread(host: &Host, id: &str) -> Result<()> {
    host.threads()
        .update_thread(id, json!({ "lastUsed": js::iso_now() }))
        .await
        .map(drop)
}

/// Threads by most recent use, reading every page unless a limit is given.
pub async fn list_threads(host: &Host, options: ThreadListOptions) -> Result<Vec<ThreadEntry>> {
    let mut metadata = Map::new();
    if options.scope == ThreadScope::Current {
        metadata.insert(
            "engagement_name".into(),
            host.env.text("DECEPTICON_ENGAGEMENT").into(),
        );
    }
    if let Some(assistant) = options.assistant_id.filter(|id| !id.is_empty()) {
        metadata.insert("assistantId".into(), assistant.into());
    }
    let metadata = Value::Object(metadata);
    let limit = options.limit.unwrap_or(100);
    let mut offset = options.offset;
    let mut result = Vec::new();
    loop {
        let search = ThreadSearch {
            metadata: metadata.clone(),
            limit,
            offset,
        };
        let page = host.threads().search_threads(search).await?;
        let page = page
            .as_array()
            .ok_or_else(|| Error::type_error("page.map is not a function"))?;
        result.extend(
            page.iter()
                .map(entry)
                .filter(|thread| options.scope != ThreadScope::Legacy || thread.legacy_metadata),
        );
        if options.limit.is_some() || page.len() < limit {
            return Ok(result);
        }
        offset += page.len();
    }
}

pub async fn load_thread_by_index(host: &Host, index: usize) -> Result<Option<ThreadEntry>> {
    let options = ThreadListOptions {
        limit: Some(1),
        offset: index,
        ..Default::default()
    };
    Ok(list_threads(host, options).await?.into_iter().next())
}

/// Refuse sessions outside the current engagement, workspace and assistants.
pub async fn validate_thread(host: &Host, id: &str, signal: AbortSignal) -> Result<ThreadEntry> {
    let saved = entry(&host.threads().get_thread(id, signal).await?);
    if saved.legacy_metadata {
        return Err(scope_error(
            "Legacy session has no engagement metadata. Review and migrate its metadata before resuming.",
        ));
    }
    let engagement = host.env.text("DECEPTICON_ENGAGEMENT");
    let foreign_path = saved
        .workspace_path
        .as_ref()
        .is_some_and(|path| !path.is_empty() && *path != host.runtime_workspace());
    if saved.engagement_name.as_deref() != Some(engagement.as_str()) || foreign_path {
        return Err(scope_error(
            "Session belongs to a different engagement or workspace. Open that engagement to resume.",
        ));
    }
    let supported = ["soundwave", "decepticon", "autobot", "decepticon_intake"];
    if !supported.contains(&saved.assistant_id.as_str()) {
        return Err(scope_error(
            "Session assistant metadata is missing or unsupported.",
        ));
    }
    Ok(saved)
}

/// Adopt a session without scope metadata. Callers must have shown the target
/// engagement and received explicit confirmation.
pub async fn claim_legacy_thread(host: &Host, id: &str) -> Result<ThreadEntry> {
    let saved = entry(
        &host
            .threads()
            .get_thread(id, AbortSignal::default())
            .await?,
    );
    if !saved.legacy_metadata {
        return validate_thread(host, id, AbortSignal::default()).await;
    }
    if !["soundwave", "decepticon", "autobot"].contains(&saved.assistant_id.as_str()) {
        return Err(scope_error(
            "Legacy session has no supported assistant; metadata must be repaired before adoption.",
        ));
    }
    let state = host.threads().get_state(id, AbortSignal::default()).await?;
    let values = &state["values"];
    if foreign_engagement(host, values) {
        return Err(scope_error(
            "Legacy checkpoint belongs to a different engagement.",
        ));
    }
    let runtime = host.runtime_workspace();
    let path = &values["workspace_path"];
    if js::truthy(path) && js::string(path) != runtime {
        return Err(scope_error(
            "Legacy checkpoint belongs to a different workspace.",
        ));
    }
    let workspace = path
        .as_str()
        .filter(|path| !path.is_empty())
        .unwrap_or(&runtime);
    save_thread(host, id, &saved.assistant_id, &saved.title, workspace).await?;
    validate_thread(host, id, AbortSignal::default()).await
}

fn foreign_engagement(host: &Host, values: &Value) -> bool {
    let saved = &values["engagement_name"];
    js::truthy(saved) && saved.as_str() != host.env.get("DECEPTICON_ENGAGEMENT").as_deref()
}

/// Read a scoped checkpoint for diagnostics without running or changing it.
pub async fn read_thread_snapshot(host: &Host, id: &str) -> Result<Value> {
    let signal = AbortSignal::timeout(Duration::from_secs(10));
    let saved = validate_thread(host, id, signal.clone()).await?;
    let state = host.threads().get_state(id, signal).await?;
    let values = &state["values"];
    let expected = saved
        .workspace_path
        .unwrap_or_else(|| host.runtime_workspace());
    let path = &values["workspace_path"];
    if foreign_engagement(host, values) || (js::truthy(path) && path.as_str() != Some(&expected)) {
        return Err(scope_error(
            "Checkpoint belongs to a different engagement or workspace.",
        ));
    }
    Ok(state)
}
