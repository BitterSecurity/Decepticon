//! Writes the conversation to a private file.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::AgentEvent;
use crate::{js, paths};

pub struct SessionSnapshot<'a> {
    pub engagement: &'a str,
    pub assistant: &'a str,
    pub thread_id: Option<&'a str>,
    pub events: &'a [AgentEvent],
}

/// Export as `[markdown|md|json] [path]`; never replaces an existing file.
pub fn export_session(env: &Env, args: &str, snapshot: &SessionSnapshot) -> Result<String> {
    let (json, requested) = parse_args(js::trim(args));
    if requested.contains('\0') {
        return Err(Error::named(
            "ExportUsageError",
            "Export path contains a null character.",
        ));
    }
    let timestamp = js::iso_now();
    let filename = if requested.is_empty() {
        let directory = export_directory(env)?;
        let extension = if json { "json" } else { "md" };
        directory.join(format!(
            "conversation-{}.{extension}",
            timestamp.replace([':', '.'], "-")
        ))
    } else {
        paths::absolute(&requested)
    };
    let content = if json {
        to_json(snapshot, &timestamp)
    } else {
        to_markdown(snapshot, &timestamp)
    };
    write_new(&filename, &content)?;
    Ok(paths::text(&filename))
}

/// The format flag and the unquoted path.
fn parse_args(args: &str) -> (bool, String) {
    let (json, rest) = ["markdown", "md", "json"]
        .iter()
        .find_map(|name| {
            let rest = args.strip_prefix(name)?;
            (rest.is_empty() || rest.starts_with(js::is_space))
                .then(|| (*name == "json", js::trim(rest)))
        })
        .unwrap_or((false, args));
    if rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        // The original's pattern does not match, which leaves the defaults.
        return (false, String::new());
    }
    let quoted = ['"', '\'']
        .iter()
        .any(|quote| rest.starts_with(*quote) && rest.ends_with(*quote));
    let end = rest.len().saturating_sub(1).max(1);
    (
        json,
        if quoted {
            rest[1..end].into()
        } else {
            rest.into()
        },
    )
}

fn export_directory(env: &Env) -> Result<PathBuf> {
    let base = match env.non_empty("DECEPTICON_WORKSPACE_PATH") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir().map_err(|error| Error::io(&error, "uv_cwd", ""))?,
    };
    let directory = paths::normalize(&base.join("exports"));
    create_private_directory(&directory)?;
    Ok(directory)
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
pub(crate) fn create_private_directory(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|error| Error::io(&error, "mkdir", &paths::text(path)))
}

fn write_new(path: &Path, content: &str) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|error| Error::io(&error, "open", &paths::text(path)))?;
    file.write_all(content.as_bytes())
        .map_err(|error| Error::io(&error, "write", ""))
}

fn to_json(snapshot: &SessionSnapshot, timestamp: &str) -> String {
    let events: Vec<Value> = snapshot.events.iter().map(AgentEvent::to_json).collect();
    let document = json!({
        "schemaVersion": 1,
        "exportedAt": timestamp,
        "engagement": snapshot.engagement,
        "assistant": snapshot.assistant,
        "threadId": snapshot.thread_id,
        "events": events,
    });
    js::stringify_pretty(&document) + "\n"
}

fn to_markdown(snapshot: &SessionSnapshot, timestamp: &str) -> String {
    let mut lines = vec![
        "# Decepticon conversation".to_owned(),
        String::new(),
        format!("Engagement: {}", snapshot.engagement),
        format!("Agent: {}", snapshot.assistant),
        format!("Thread: {}", snapshot.thread_id.unwrap_or("not started")),
        format!("Exported: {timestamp}"),
        String::new(),
    ];
    for event in snapshot.events {
        let agent = event.subagent.as_deref().filter(|name| !name.is_empty());
        let suffix = agent.map(|name| format!(" · {name}")).unwrap_or_default();
        lines.push(format!("## {}{suffix}", event.kind.as_str()));
        lines.extend([String::new(), event.content.clone(), String::new()]);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EventKind;

    fn event() -> AgentEvent {
        AgentEvent {
            id: "event-1".into(),
            timestamp: 1,
            ..AgentEvent::new(EventKind::AiMessage, "관측 결과\nsecond line")
        }
    }

    fn export(args: &str, events: &[AgentEvent]) -> Result<String> {
        let snapshot = SessionSnapshot {
            engagement: "test-local",
            assistant: "autobot",
            thread_id: Some("thread-1"),
            events,
        };
        export_session(&Env::default(), args, &snapshot)
    }

    #[test]
    fn preserves_the_complete_conversation_in_a_private_json_file() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("conversation.json");
        export(&format!("json {}", path.display()), &[event()]).expect("export");
        let text = std::fs::read_to_string(&path).expect("file");
        let saved: Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(saved["events"][0]["content"], "관측 결과\nsecond line");
        assert_eq!(saved["threadId"], "thread-1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                path.metadata().expect("metadata").permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn leaves_an_existing_export_untouched() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("conversation.md");
        let args = format!("markdown {}", path.display());
        export(&args, &[event()]).expect("export");
        let before = std::fs::read_to_string(&path).expect("file");
        let error = export(&args, &[]).expect_err("existing file");
        assert_eq!(error.code, Some("EEXIST"));
        assert_eq!(
            error.message,
            format!("EEXIST: file already exists, open '{}'", path.display())
        );
        assert_eq!(std::fs::read_to_string(&path).expect("file"), before);
    }

    #[test]
    fn accepts_a_quoted_path_containing_spaces_without_running_shell_syntax() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("$(not-a-command) conversation.md");
        export(&format!("markdown \"{}\"", path.display()), &[event()]).expect("export");
        let text = std::fs::read_to_string(&path).expect("file");
        assert!(text.contains("\n## ai_message\n\n관측 결과\nsecond line\n"));
    }

    #[test]
    fn defaults_to_a_private_directory_in_the_workspace() {
        let directory = tempfile::tempdir().expect("directory");
        let env = Env::from_pairs([(
            "DECEPTICON_WORKSPACE_PATH",
            directory.path().to_string_lossy(),
        )]);
        let snapshot = SessionSnapshot {
            engagement: "e",
            assistant: "a",
            thread_id: None,
            events: &[],
        };
        let name = export_session(&env, "", &snapshot).expect("export");
        assert!(
            name.starts_with(
                &*directory
                    .path()
                    .join("exports/conversation-")
                    .to_string_lossy()
            )
        );
        assert!(name.ends_with("Z.md"));
        assert_eq!(parse_args("json\n\"a b\""), (true, "a b".into()));
        assert_eq!(parse_args("jsonx"), (false, "jsonx".into()));
        assert_eq!(parse_args("json a\nb"), (false, String::new()));
        assert_eq!(parse_args("\""), (false, String::new()));
    }
}
