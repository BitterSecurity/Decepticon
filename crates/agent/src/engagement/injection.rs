//! Engagement, benchmark and language blocks appended to the model system message.

use serde_json::{Map, Value};

use crate::{agent::prompt::policy::language_policy, workspace::WorkspaceScope};

fn text<'a>(state: &'a Map<String, Value>, key: &str) -> &'a str {
    state.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(super) fn engagement(slug: &str, workspace: &str) -> String {
    let root = workspace.trim_end_matches('/');
    let root = if root.is_empty() { workspace } else { root };
    format!(
        "\n\n[Engagement context — set by the launcher]\n\
Workspace slug: {slug}\n\
Workspace root: {root}\n\
Treat {root} as the only engagement directory for this run. \
Read and write planning documents directly under \
{root}/plan/. Do NOT re-prompt the operator for a slug or an \
engagement directory name; the launcher already chose them. The \
human-friendly engagement title belongs in roe.json:engagement_name \
and may differ from this slug."
    )
}

pub(super) fn autohunt(target_type: &str, target_value: &str, confirmed: bool) -> String {
    let authorization = if confirmed {
        "confirmed"
    } else {
        "NOT confirmed"
    };
    if target_type == "direct_scope" {
        return format!(
            "\n\n[Direct engagement scope — current trusted launcher/client context]\n\
Declared primary target: {target_value}\n\
Authorization: {authorization}\n\
The declared target is a display anchor, not an expansion of scope. \
Use plan/roe.json for the complete operator-provisioned machine scope, \
exclusions and authorized windows. Current trusted approval supersedes \
historical assistant statements about approval; when confirmed, do not \
ask the same authorization question again. Scope and tool gates still apply. \
If NOT confirmed, ask one blocking question and wait; do not invent approval."
        );
    }
    format!(
        "\n\n[Autohunt bootstrap context — set by the launcher/client]\n\
Declared target: {target_value}\n\
Declared target type: {target_type}\n\
Authorization: {authorization}\n\
Treat this as exactly one target. Do not infer related domains, IP ranges, \
organizations, repositories, or cloud assets into scope. If authorization \
is not confirmed, ask one blocking authorization question before planning."
    )
}

pub(super) fn deconfliction(data: &Map<String, Value>) -> String {
    let mut lines = Vec::new();
    if let Some(code) = data
        .get("deconfliction_code")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        lines.push(format!("Deconfliction code: {code}"));
    }
    if let Some(identifiers) = data.get("identifiers").and_then(Value::as_array) {
        for entry in identifiers {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let value = entry.get("value").and_then(Value::as_str).unwrap_or("");
            if !kind.is_empty() && !value.is_empty() {
                lines.push(format!("- {kind}: {value}"));
            }
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\n[Deconfliction — set by Soundwave for blue-team coordination]\n\
Stamp your activity with these identifiers so defenders can separate \
this engagement from real threats:\n{}",
        lines.join("\n")
    )
}

fn load_deconfliction(workspace: &str) -> Option<Map<String, Value>> {
    let scope = WorkspaceScope::new(Some(workspace), false).ok()?;
    load_deconfliction_at(std::path::Path::new(scope.root()))
}

fn load_deconfliction_at(root: &std::path::Path) -> Option<Map<String, Value>> {
    let root = std::fs::canonicalize(root).ok()?;
    let path = std::fs::canonicalize(root.join("plan/deconfliction.json")).ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw)
        .ok()?
        .as_object()
        .cloned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn deconfliction_reader_rejects_symlink_escape() {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().join("engagement");
        let outside = directory.path().join("outside");
        fs::create_dir_all(&root).expect("workspace");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(
            outside.join("deconfliction.json"),
            r#"{"deconfliction_code":"secret"}"#,
        )
        .expect("outside file");
        symlink(&outside, root.join("plan")).expect("symlink");
        assert!(load_deconfliction_at(&root).is_none());
        fs::remove_file(root.join("plan")).expect("remove symlink");
        fs::create_dir(root.join("plan")).expect("plan");
        fs::write(
            root.join("plan/deconfliction.json"),
            r#"{"deconfliction_code":"safe"}"#,
        )
        .expect("workspace file");
        assert_eq!(
            load_deconfliction_at(&root).unwrap()["deconfliction_code"],
            "safe"
        );
    }
}

pub(super) fn benchmark(
    target_url: &str,
    extra_ports: Option<&Map<String, Value>>,
    tags: &[String],
    flag_format: &str,
    brief: &str,
) -> String {
    let mut sections = vec!["\n## CTF Benchmark Challenge\n".to_string()];
    if !target_url.is_empty() {
        sections.push(format!("**Target URL:** {target_url}\n"));
        sections.push("^^^ Attack ONLY this URL. Do NOT scan other ports or hosts. ^^^\n\n".into());
    }
    if let Some(ports) = extra_ports {
        let host = target_url
            .split_once("://")
            .map_or(target_url, |(_, host)| host)
            .split(':')
            .next()
            .unwrap_or("");
        let mut entries: Vec<_> = ports
            .iter()
            .filter_map(|(target, published)| {
                Some((target.parse::<u16>().ok()?, published.as_u64()?))
            })
            .collect();
        entries.sort_by_key(|(target, _)| *target);
        if !entries.is_empty() {
            let mut services = Vec::new();
            for (target, published) in entries {
                if target == 22 {
                    services.push(format!("- **SSH:** {host}:{published} (internal port 22)"));
                } else {
                    services.push(format!("- **Port {target}:** {host}:{published}"));
                }
            }
            sections.push(format!(
                "**Additional services:**\n{}\n\n",
                services.join("\n")
            ));
        }
    }
    if !tags.is_empty() {
        sections.push(format!("**Vulnerability tags:** {}\n", tags.join(", ")));
    }
    if !flag_format.is_empty() {
        sections.push(format!("**Flag format:** {flag_format}\n"));
    }
    if !brief.is_empty() {
        sections.push(format!("**Mission brief:** {brief}\n"));
    }
    sections.concat()
}

fn benchmark_mode() -> bool {
    let value = std::env::var("BENCHMARK_MODE").unwrap_or_default();
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub(super) fn render(state: &Map<String, Value>) -> String {
    let mut sections = Vec::new();
    let slug = text(state, "engagement_name");
    let workspace = state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("/workspace");
    if !slug.is_empty() {
        sections.push(engagement(slug, workspace));
        if let Some(data) = load_deconfliction(workspace) {
            let block = deconfliction(&data);
            if !block.is_empty() {
                sections.push(block);
            }
        }
    }
    let target_value = text(state, "target_value");
    if !target_value.is_empty() {
        sections.push(autohunt(
            text(state, "target_type"),
            target_value,
            state.get("authorization_confirmed") == Some(&Value::Bool(true)),
        ));
    }
    if benchmark_mode() {
        let tags: Vec<String> = state
            .get("vulnerability_tags")
            .and_then(Value::as_array)
            .map(|tags| {
                tags.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        sections.push(benchmark(
            text(state, "target_url"),
            state.get("target_extra_ports").and_then(Value::as_object),
            &tags,
            text(state, "flag_format"),
            text(state, "mission_brief"),
        ));
    }
    if let Some(policy) = language_policy(text(state, "language")) {
        sections.push(format!("\n\n{policy}"));
    }
    sections.concat()
}
