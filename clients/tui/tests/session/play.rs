//! Plays a script and compares each screen with the recording.

use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use rustix::process::Signal;
use serde_json::{Map, Value, json};

use crate::backend::Backend;
use crate::pty::Terminal;

pub enum Step {
    /// Type this.
    Keys(&'static str),
    /// Type a line and send it.
    Line(&'static str),
    /// The same, but slowly.
    Command(&'static str),
    /// Wait until the screen shows this text.
    See(&'static str),
    /// Wait until this text is gone.
    Gone(&'static str),
    /// Compare the screen once it stops changing.
    Screen(&'static str),
    /// Compare the screen but for the running clock.
    Busy(&'static str),
    Resize(u16, u16),
    Terminate(Signal),
    /// The client ends with this status; the signal it died of is negative.
    Exit(i32),
}

pub struct Script {
    pub name: &'static str,
    pub size: (u16, u16),
    pub args: &'static [&'static str],
    pub env: &'static [(&'static str, &'static str)],
    pub steps: &'static [Step],
}

pub fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/session/{name}.json"))
}

/// The client, or the original while recording.
pub fn client() -> Command {
    match std::env::var("RECORD") {
        Ok(line) => {
            let mut words = line.split(' ');
            let mut command = Command::new(words.next().expect("program"));
            command.args(words);
            command
        }
        Err(_) => Command::new(env!("CARGO_BIN_EXE_decepticon-tui")),
    }
}

fn command(script: &Script, url: &str, home: &Path) -> Command {
    let mut command = client();
    let path = std::env::var_os("PATH").unwrap_or_default();
    command.args(script.args).current_dir(home).env_clear();
    command
        .env("PATH", path)
        .env("HOME", home)
        .env("TERM", "xterm-256color");
    command.envs([
        ("NODE_ENV", "production"),
        ("COLORTERM", "truecolor"),
        ("LANG", "C.UTF-8"),
        ("TZ", "UTC"),
        // The recordings show `v1`; the client drops one leading `v`.
        ("DECEPTICON_VERSION", "vv1"),
        ("DECEPTICON_API_URL", url),
        ("BLUE_MONITOR_URL", url),
        ("BLUE_SENSOR_URL", url),
        ("DECEPTICON_ASSISTANT_ID", "soundwave"),
        ("DECEPTICON_ENGAGEMENT", "acme"),
        ("DECEPTICON_WORKSPACE_PATH", "/w"),
    ]);
    command.envs(script.env.iter().copied());
    command
}

/// Dates differ each time.
fn without_dates(requests: Vec<Value>) -> Value {
    let date = Regex::new(r"\d{4}-\d\d-\d\dT[0-9:.]+Z").expect("pattern");
    let text = json!(requests).to_string();
    serde_json::from_str(&date.replace_all(&text, "DATE")).expect("JSON")
}

/// Clocks and spinners look different each time.
fn mask(text: &str) -> String {
    let spinner = Regex::new("[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏✶✸✹✺✷·✢✳✻✽]").expect("pattern");
    let clock = Regex::new(r"\d+(\.\d+)?s\b").expect("pattern");
    clock
        .replace_all(&spinner.replace_all(text, "*"), "Ns")
        .into_owned()
}

pub fn play(script: &Script) -> Value {
    let home = tempfile::tempdir().expect("home");
    let backend = Backend::start();
    let (columns, rows) = script.size;
    let mut terminal = Terminal::run(command(script, backend.url(), home.path()), columns, rows);
    let mut shown = Map::new();
    let home_path = home.path().to_string_lossy().into_owned();
    let snapshot = |terminal: &Terminal| {
        let shown = terminal.screen(|screen| {
            json!({ "alternate": screen.is_alternate(), "scrollback": screen.scrollback, "modes": screen.modes,
                "commands": screen.commands, "rows": screen.styled() })
        });
        let shown = shown.to_string().replace(&home_path, "HOME");
        serde_json::from_str::<Value>(&shown).expect("JSON")
    };
    for step in script.steps {
        match step {
            Step::Keys(keys) => terminal.send(keys),
            Step::Line(text) => {
                terminal.send(text);
                terminal.wait_for(&format!("› {text}"));
                terminal.send("\r");
            }
            Step::Command(text) => {
                terminal.send(text);
                terminal.wait_for(&format!("› {text}"));
                // The screen may be busy, so there is nothing to wait for.
                std::thread::sleep(std::time::Duration::from_millis(400));
                terminal.send("\r");
            }
            Step::See(text) => terminal.wait_for(text),
            Step::Gone(text) => terminal.wait_until(text, |screen| !screen.text().contains(text)),
            Step::Screen(name) => {
                terminal.settle();
                shown.insert((*name).into(), snapshot(&terminal));
            }
            Step::Busy(name) => {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let text = terminal.screen(|screen| screen.text());
                let lines: Vec<String> = mask(&text).lines().map(Into::into).collect();
                shown.insert((*name).into(), json!(lines));
            }
            Step::Resize(columns, rows) => terminal.resize(*columns, *rows),
            Step::Terminate(signal) => terminal.terminate(*signal),
            Step::Exit(expected) => {
                use std::os::unix::process::ExitStatusExt;
                let status = terminal.wait();
                let code = status.code().or(status.signal().map(|signal| -signal));
                shown.insert("end".into(), snapshot(&terminal));
                if std::env::var("RECORD").is_err() {
                    assert_eq!(code, Some(*expected), "{}", terminal.raw());
                }
                shown.insert("status".into(), json!(code));
            }
        }
    }
    shown.insert("requests".into(), without_dates(backend.requests()));
    Value::Object(shown)
}

fn explain(name: &str, key: &str, actual: &Value, expected: &Value) -> String {
    let text = |value: &Value| match value["rows"].as_array().or(value.as_array()) {
        Some(rows) => rows.iter().map(|row| format!("{row}\n")).collect(),
        None => value.to_string(),
    };
    let rest = |value: &Value| {
        let mut value = value.clone();
        value
            .as_object_mut()
            .map(|members| members.shift_remove("rows"));
        if value.is_object() {
            value.to_string()
        } else {
            String::new()
        }
    };
    let (new, old) = (text(actual), text(expected));
    let diff = similar::TextDiff::from_lines(&old, &new);
    let diff = diff
        .unified_diff()
        .context_radius(1)
        .header("original", "ours")
        .to_string();
    format!("{name}/{key}\n{diff}{}\n{}\n", rest(expected), rest(actual))
}

pub fn check(script: &Script) {
    let actual = play(script);
    let path = golden(script.name);
    if std::env::var("RECORD").is_ok() {
        std::fs::create_dir_all(path.parent().expect("directory")).expect("directory");
        let mut text = String::from("{\n");
        let members = actual.as_object().expect("screens");
        let lines: Vec<String> = members
            .iter()
            .map(|(key, value)| format!("{}: {value}", json!(key)))
            .collect();
        text.push_str(&lines.join(",\n"));
        std::fs::write(path, text + "\n}\n").expect("recording");
        return;
    }
    let text = std::fs::read_to_string(&path).expect("recording");
    let expected: Value = serde_json::from_str(&text).expect("JSON");
    let members = expected.as_object().expect("screens");
    let wrong = members
        .iter()
        .filter(|(key, value)| actual[key.as_str()] != **value);
    let report: String = wrong
        .map(|(key, value)| explain(script.name, key, &actual[key], value))
        .collect();
    assert!(report.is_empty(), "{report}");
}
