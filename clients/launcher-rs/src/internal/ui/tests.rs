//! Golden files in tests/golden/ui come from the Go implementation.

mod accessible;
mod forms;
mod list;
mod output;
mod text;
mod theme;

use serde::de::DeserializeOwned;

use super::tea::{Cmd, Key, Msg};

pub fn golden<T: DeserializeOwned>(name: &str) -> T {
    let path = golden_path(name);
    let text = std::fs::read(&path).unwrap();
    serde_json::from_slice(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

fn golden_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/ui")
        .join(name)
}

/// The messages for one step of a golden script, such as `key:ctrl+a down`,
/// `text:abc` or `size:80x24`.
fn messages(step: &str) -> Vec<Msg> {
    let (kind, rest) = step.split_once(':').unwrap_or((step, ""));
    match kind {
        "key" => rest
            .split_whitespace()
            .map(|name| Msg::Key(Key::named(name)))
            .collect(),
        "text" => rest
            .chars()
            .map(|c| Msg::Key(Key::text(&c.to_string())))
            .collect(),
        "paste" => vec![Msg::Paste(rest.to_string())],
        "size" => {
            let (width, height) = rest.split_once('x').unwrap();
            let (width, height) = (width.parse().unwrap(), height.parse().unwrap());
            vec![Msg::WindowSize { width, height }]
        }
        "focus" => vec![Msg::Focus],
        "blur" => vec![Msg::Blur],
        _ => panic!("{step}"),
    }
}

/// The messages a command sends at once. Timers are left out.
fn sent(command: Cmd) -> Vec<Msg> {
    match command {
        Cmd::Send(msg) => vec![msg],
        Cmd::Batch(commands) => commands.into_iter().flat_map(sent).collect(),
        _ => Vec::new(),
    }
}
