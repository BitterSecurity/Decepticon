//! Compact text for paths, durations and tool calls.

use serde_json::Value;

use crate::js;
use crate::types::{Args, EventKind, Status};

/// Strip the `/workspace/` prefix for display.
pub fn short_path(path: &str) -> &str {
    if path == "/workspace" {
        "/"
    } else {
        path.strip_prefix("/workspace/").unwrap_or(path)
    }
}

/// Milliseconds as `1m 23s` or `45s`.
pub fn format_duration(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    match (seconds / 60, seconds % 60) {
        (minutes, 0) => format!("{minutes}m"),
        (minutes, rest) => format!("{minutes}m {rest}s"),
    }
}

/// `1500` as `1.5K`.
pub fn format_number(value: f64) -> String {
    if value >= 1_000_000.0 {
        format!("{}M", to_fixed_1(value / 1_000_000.0))
    } else if value >= 1_000.0 {
        format!("{}K", to_fixed_1(value / 1_000.0))
    } else {
        js::number(value)
    }
}

/// `value.toFixed(1)` for positive values: a tie rounds up, not to even.
pub fn to_fixed_1(value: f64) -> String {
    let quarter = value * 4.0;
    let tie = quarter.fract() == 0.0 && quarter % 2.0 != 0.0;
    let value = if tie {
        (value * 10.0).ceil() / 10.0
    } else {
        value
    };
    format!("{value:.1}")
}

/// Skill name of a skill-loading call, by path or bare name.
pub fn extract_skill_name(args: &Args) -> Option<String> {
    let path = ["skill_path", "file_path", "name_or_path"]
        .iter()
        .find_map(|name| args.get(*name).filter(|value| !value.is_null()))
        .map(js::string)
        .filter(|path| !path.is_empty())?;
    if !path.contains("/skills/") {
        return (!path.contains('/')).then_some(path);
    }
    let parts: Vec<&str> = path.split('/').collect();
    let skills = parts.iter().position(|part| *part == "skills")?;
    let directory = parts
        .len()
        .checked_sub(2)
        .map(|index| parts[index])
        .unwrap_or_default();
    if !directory.is_empty() && directory != "skills" {
        return Some(directory.into());
    }
    parts.get(skills + 1).map(|part| (*part).into())
}

/// The first lines, plus a count of the rest.
pub fn truncate_lines(content: &str, max: usize) -> Vec<String> {
    let lines: Vec<&str> = content.split('\n').collect();
    let mut shown: Vec<String> = lines.iter().take(max).map(|line| (*line).into()).collect();
    if lines.len() > max {
        shown.push(format!("... ({} more lines)", lines.len() - max));
    }
    shown
}

fn compact_label(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Update",
        "ls" => "List",
        "glob" => "Glob",
        "grep" => "Grep",
        "execute" => "Bash",
        _ => return None,
    })
}

/// `text` cut to `max` UTF-16 units including a trailing `...`.
pub fn ellipsize(text: &str, max: usize) -> String {
    if js::len(text) > max {
        format!("{}...", js::slice(text, 0, max - 3))
    } else {
        text.into()
    }
}

/// A string argument; `null` and missing are `None`.
pub fn arg_text(args: &Args, name: &str) -> Option<String> {
    args.get(name)
        .filter(|value| !value.is_null())
        .map(js::string)
}

/// One-line tool call for sub-agent activity, such as `Read(recon/nmap.txt)`.
pub fn compact_tool_line(
    kind: EventKind,
    tool: Option<&str>,
    args: Option<&Args>,
    status: Option<Status>,
    content: &str,
) -> String {
    let empty = Args::new();
    let args = args.unwrap_or(&empty);
    if status == Some(Status::Error) && !content.is_empty() {
        return format!(
            "Error: {}",
            ellipsize(content.split('\n').next().unwrap_or_default(), 80)
        );
    }
    if kind == EventKind::BashResult {
        return format!(
            "Bash({})",
            ellipsize(&arg_text(args, "command").unwrap_or_default(), 60)
        );
    }
    let tool = tool.unwrap_or_default();
    if let Some(label) = compact_label(tool) {
        let argument = primary_arg(tool, args);
        return if argument.is_empty() {
            label.into()
        } else {
            format!("{label}({argument})")
        };
    }
    if tool.is_empty() {
        return "Unknown tool".into();
    }
    match args
        .values()
        .find(|value| !value.is_null() && value.as_str() != Some(""))
    {
        Some(value) => format!("{tool}({})", ellipsize(&js::string(value), 50)),
        None => tool.into(),
    }
}

fn primary_arg(tool: &str, args: &Args) -> String {
    let value = |name: &str| arg_text(args, name);
    match tool {
        "read_file" | "write_file" | "edit_file" => {
            short_path(&value("file_path").unwrap_or_default()).into()
        }
        "ls" => short_path(&value("path").unwrap_or_else(|| "/".into())).into(),
        "glob" | "grep" => value("pattern").unwrap_or_default(),
        "execute" => ellipsize(&value("command").unwrap_or_default(), 60),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> Args {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn shortens_workspace_paths() {
        assert_eq!(short_path("/workspace/scans/nmap.txt"), "scans/nmap.txt");
        assert_eq!(short_path("/workspace"), "/");
        assert_eq!(short_path("/etc/hosts"), "/etc/hosts");
    }

    #[test]
    fn formats_durations() {
        for (ms, text) in [
            (45_000, "45s"),
            (83_000, "1m 23s"),
            (120_000, "2m"),
            (45_999, "45s"),
        ] {
            assert_eq!(format_duration(ms), text);
        }
    }

    #[test]
    fn formats_numbers() {
        for (value, text) in [
            (42.0, "42"),
            (999.0, "999"),
            (1_500.0, "1.5K"),
            (12_345.0, "12.3K"),
            (1_250.0, "1.3K"),
            (1_500_000.0, "1.5M"),
        ] {
            assert_eq!(format_number(value), text);
        }
    }

    #[test]
    fn extracts_skill_names() {
        for (value, name) in [
            (json!({ "file_path": "/workspace/foo.txt" }), None),
            (json!({}), None),
            (
                json!({ "file_path": "/skills/recon/nmap/SKILL.md" }),
                Some("nmap"),
            ),
            (
                json!({ "file_path": "/skills/recon/SKILL.md" }),
                Some("recon"),
            ),
            (
                json!({ "name_or_path": "kerberoasting" }),
                Some("kerberoasting"),
            ),
        ] {
            assert_eq!(extract_skill_name(&args(value)).as_deref(), name);
        }
    }

    #[test]
    fn truncates_lines_with_a_summary() {
        assert_eq!(truncate_lines("a\nb\nc", 5), ["a", "b", "c"]);
        let content = (0..10)
            .map(|index| format!("line{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shown = truncate_lines(&content, 3);
        assert_eq!(
            (shown.len(), shown[0].as_str(), shown[3].as_str()),
            (4, "line0", "... (7 more lines)")
        );
    }

    #[test]
    fn compacts_tool_calls() {
        let line = |kind, tool, value, status, content| {
            compact_tool_line(kind, tool, Some(&args(value)), status, content)
        };
        let tool = EventKind::ToolResult;
        assert_eq!(
            line(
                EventKind::BashResult,
                None,
                json!({ "command": "id" }),
                None,
                ""
            ),
            "Bash(id)"
        );
        assert_eq!(
            line(
                tool,
                Some("read_file"),
                json!({ "file_path": "/workspace/a" }),
                None,
                ""
            ),
            "Read(a)"
        );
        assert_eq!(line(tool, Some("ls"), json!({}), None, ""), "List(/)");
        assert_eq!(
            line(tool, Some("x"), json!({ "a": "", "b": 4 }), None, ""),
            "x(4)"
        );
        assert_eq!(
            line(tool, Some("x"), json!({}), Some(Status::Error), "bad\nmore"),
            "Error: bad"
        );
        assert_eq!(line(tool, None, json!({}), None, ""), "Unknown tool");
    }
}
