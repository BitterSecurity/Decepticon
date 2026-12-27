//! Starts that fail before a session opens.

use std::process::Stdio;

use serde_json::{Value, json};

use crate::play::{client, golden};

/// Exit status and standard error.
fn run(env: &[(&str, &str)]) -> Value {
    let home = tempfile::tempdir().expect("home");
    let output = client()
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("NODE_ENV", "production")
        // Nothing listens on this port.
        .env("DECEPTICON_API_URL", "http://127.0.0.1:9")
        .env("BLUE_MONITOR_URL", "http://127.0.0.1:9")
        .envs(env.iter().copied())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .output()
        .expect("client");
    json!([
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    ])
}

#[test]
fn fails_like_the_original() {
    let actual = json!({
        "no terminal": run(&[]),
        "no terminal inline": run(&[("DECEPTICON_TUI", "inline")]),
        "effort": run(&[("DECEPTICON_LLM__EFFORT", "extreme")]),
        "compaction": run(&[("DECEPTICON_LLM__AUTOCOMPACT", "-1")]),
    });
    let path = golden("exits");
    if std::env::var("RECORD").is_ok() {
        let text = serde_json::to_string_pretty(&actual).expect("JSON");
        std::fs::write(path, text + "\n").expect("recording");
        return;
    }
    let text = std::fs::read_to_string(path).expect("recording");
    let expected: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(actual, expected);
}
