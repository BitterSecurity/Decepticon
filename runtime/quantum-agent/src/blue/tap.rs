//! Batch replay of sandbox and target session logs for Blue Cell scans.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use regex::Regex;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct TapEvent {
    pub ts: f64,
    pub source: String,
    pub actor_process: String,
    pub actor_command_line: String,
    pub network_destinations: Vec<String>,
    pub raw: String,
}

impl TapEvent {
    pub fn to_dict(&self) -> Value {
        json!({
            "ts": self.ts,
            "source": self.source,
            "actor": {
                "process": self.actor_process,
                "command_line": self.actor_command_line,
            },
            "network": {
                "destinations": self.network_destinations,
            },
            "event": {
                "outcome": "unknown",
            },
            "raw": self.raw,
        })
    }
}

pub fn read_batch(workspace: &Path) -> Vec<TapEvent> {
    let now = unix_now();
    let mut events = Vec::new();
    for path in log_paths(workspace) {
        let source = source_for(&path);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        for line in content.lines() {
            if let Some(event) = parse_line(line, &source, now) {
                events.push(event);
            }
        }
    }
    events.sort_by(|left, right| left.ts.total_cmp(&right.ts));
    events
}

fn log_paths(workspace: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for base in [
        workspace.join(".sessions"),
        workspace.join(".sessions/_target"),
    ] {
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_file()
                && matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("log" | "jsonl")
                )
            {
                paths.push(path);
            }
        }
    }
    paths
}

fn source_for(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    if path
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        == Some("_target")
    {
        format!("target.{stem}")
    } else {
        format!("sandbox.tmux.{stem}")
    }
}

fn parse_line(line: &str, source: &str, fallback_ts: f64) -> Option<TapEvent> {
    let sanitised = strip_ansi(line.trim_end());
    if sanitised.trim().is_empty() {
        return None;
    }
    let ts = leading_timestamp(&sanitised).unwrap_or(fallback_ts);
    Some(TapEvent {
        ts,
        source: source.to_owned(),
        actor_process: leading_command(&sanitised),
        actor_command_line: sanitised.clone(),
        network_destinations: destinations(&sanitised),
        raw: sanitised,
    })
}

fn strip_ansi(text: &str) -> String {
    ansi_re().replace_all(text, "").into_owned()
}

fn ansi_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]|\x1b\][^\x07]*\x07|\x1b[()][AB012]").expect("ansi")
    })
}

fn leading_timestamp(line: &str) -> Option<f64> {
    let captures = ts_re().captures(line)?;
    parse_stamp(captures.get(1)?.as_str())
}

fn ts_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:\[)?(\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+\-]\d{2}:?\d{2})?)(?:\])?",
        )
        .expect("timestamp")
    })
}

fn parse_stamp(raw: &str) -> Option<f64> {
    let stamp = raw.replace('T', " ");
    if let Some(body) = stamp.strip_suffix('Z') {
        return parse_aware(&format!("{body}+00:00"));
    }
    if stamp.contains('+') || stamp.rfind('-').is_some_and(|idx| idx > 10) {
        let normalized = if stamp.len() >= 5 && stamp.as_bytes()[stamp.len() - 5] != b':' {
            let (head, tail) = stamp.split_at(stamp.len() - 2);
            format!("{head}:{tail}")
        } else {
            stamp
        };
        return parse_aware(&normalized);
    }
    let naive = NaiveDateTime::parse_from_str(&stamp, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(&stamp, "%Y-%m-%d %H:%M:%S"))
        .ok()?;
    Local
        .from_local_datetime(&naive)
        .single()
        .map(datetime_seconds)
}

fn parse_aware(stamp: &str) -> Option<f64> {
    DateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S%.f%:z")
        .or_else(|_| DateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S%:z"))
        .ok()
        .map(datetime_seconds)
}

fn datetime_seconds<T: TimeZone>(stamp: DateTime<T>) -> f64 {
    stamp.timestamp() as f64 + f64::from(stamp.timestamp_subsec_micros()) / 1_000_000.0
}

fn leading_command(line: &str) -> String {
    cmd_re()
        .captures(line)
        .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
        .map(|found| found.as_str().to_owned())
        .unwrap_or_default()
}

fn cmd_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\$\s*([\w./\-]+)|^([\w./\-]+)\s").expect("command"))
}

fn destinations(line: &str) -> Vec<String> {
    let mut found: Vec<String> = dest_re()
        .find_iter(line)
        .map(|item| item.as_str().trim_end_matches(['.', ',', ';']).to_owned())
        .collect();
    found.sort();
    found.dedup();
    found
}

fn dest_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"https?://[^\s]+|\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("destination")
    })
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn batch_replay_strips_ansi_and_reads_target_logs() {
        let workspace = tempfile::tempdir().unwrap();
        let sessions = workspace.path().join(".sessions");
        fs::create_dir_all(sessions.join("_target")).unwrap();
        fs::write(
            sessions.join("pane.log"),
            "\u{1b}[31m2026-01-02T03:04:05Z GetUserSPNs -request\u{1b}[0m\n\n",
        )
        .unwrap();
        fs::write(
            sessions.join("_target").join("dc01.log"),
            "secretsdump.py -just-dc\n",
        )
        .unwrap();
        let events = read_batch(workspace.path());
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].source, "sandbox.tmux.pane");
        assert_eq!(
            events[0].actor_command_line,
            "2026-01-02T03:04:05Z GetUserSPNs -request"
        );
        assert_eq!(events[0].ts, 1_767_323_045.0);
        assert_eq!(events[1].source, "target.dc01");
        assert_eq!(events[1].actor_process, "secretsdump.py");
    }
}
