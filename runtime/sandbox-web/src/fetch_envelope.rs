//! JSON result boundary for the sandbox web fetch command.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::reporting::FetchResult;

pub const INLINE_CONTENT_LIMIT: usize = 15_000;

pub struct FetchCommandOutput {
    pub envelope: Value,
    pub exit_code: i32,
}

pub fn fetch_envelope(
    result: &FetchResult,
    workspace: Option<&Path>,
    url_tag: u64,
) -> FetchCommandOutput {
    let mut envelope = result.to_dict();
    let fields = envelope
        .as_object_mut()
        .expect("FetchResult::to_dict always returns an object");
    let truncated = result.content.chars().count() > INLINE_CONTENT_LIMIT;
    let content = if truncated {
        result.content.chars().take(INLINE_CONTENT_LIMIT).collect()
    } else {
        result.content.clone()
    };
    fields.insert("content".to_owned(), Value::String(content));
    fields.insert("content_truncated".to_owned(), Value::Bool(truncated));
    if truncated {
        let tag: String = url_tag.to_string().chars().take(12).collect();
        let path = offload_content(&result.content, workspace, &tag);
        fields.insert(
            "content_path".to_owned(),
            path.map_or(Value::Null, Value::String),
        );
    }

    FetchCommandOutput {
        envelope,
        exit_code: if result.ok { 0 } else { 1 },
    }
}

fn offload_content(content: &str, workspace: Option<&Path>, tag: &str) -> Option<String> {
    let workspace = workspace.filter(|path| !path.as_os_str().is_empty())?;
    let scratch = workspace.join(".scratch");
    fs::create_dir_all(&scratch).ok()?;
    let path = scratch.join(format!("web_{tag}.html"));
    fs::write(&path, content).ok()?;
    path.to_str().map(str::to_owned)
}
