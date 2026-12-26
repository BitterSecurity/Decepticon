//! Replays keys and mouse events recorded with the Ink client.

mod prompt;
#[path = "../render/records.rs"]
#[allow(dead_code, reason = "shared with the rendering tests")]
mod records;
mod widget;

use decepticon_tui::composer::words::{next_word, previous_word};
use decepticon_tui::js;
use decepticon_tui::terminal::keypress::parse_keypress;
use decepticon_tui::terminal::{Input, InputReader, Key};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

/// The recording, or a fresh one named by `WIDGETS`.
fn golden() -> Value {
    let text = match std::env::var("WIDGETS") {
        Ok(path) => std::fs::read_to_string(path).expect("recording"),
        Err(_) => include_str!("../golden/widgets.json").into(),
    };
    serde_json::from_str(&text).expect("JSON")
}

/// Everything in one read, including a held back escape.
fn inputs(reader: &mut InputReader, sequence: &str) -> Vec<Input> {
    let mut inputs = reader.read(sequence.as_bytes());
    inputs.extend(reader.tick(Instant::now() + Duration::from_secs(1)));
    inputs
}

fn names(key: Key) -> String {
    let names = [
        ("upArrow", key.up),
        ("downArrow", key.down),
        ("leftArrow", key.left),
        ("rightArrow", key.right),
        ("pageUp", key.page_up),
        ("pageDown", key.page_down),
        ("home", key.home),
        ("end", key.end),
        ("return", key.enter),
        ("escape", key.escape),
        ("ctrl", key.ctrl),
        ("shift", key.shift),
        ("tab", key.tab),
        ("backspace", key.backspace),
        ("delete", key.delete),
        ("meta", key.meta),
    ];
    let names = names.iter().filter(|(_, on)| *on).map(|(name, _)| *name);
    names.collect::<Vec<_>>().join(" ")
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

#[test]
fn reads_keys_like_ink() {
    let golden = golden();
    let mut wrong = Vec::new();
    for sample in list(&golden["keys"]) {
        let sequence = sample[0].as_str().expect("sequence");
        let mut reader = InputReader::default();
        let keys = inputs(&mut reader, sequence)
            .into_iter()
            .filter_map(|input| match input {
                Input::Key(raw) => Some(parse_keypress(&raw)),
                Input::Mouse(_) => None,
            });
        let heard: Vec<Value> = keys
            .map(|(input, key)| json!([input, names(key)]))
            .collect();
        if Value::from(heard.clone()) != sample[1] {
            wrong.push(format!("{sample} was {}", Value::from(heard)));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// `start prev next` for every character boundary.
fn word_positions(text: &str) -> Value {
    let unit = |at: usize| js::len(&text[..at]);
    let bounds = text.char_indices().map(|(at, _)| at).chain([text.len()]);
    let position = |at| {
        json!([
            unit(at),
            unit(previous_word(text, at)),
            unit(next_word(text, at))
        ])
    };
    bounds.map(position).collect()
}

#[test]
fn finds_the_same_words() {
    let mut wrong = Vec::new();
    for sample in list(&golden()["words"]) {
        let text = sample["text"].as_str().expect("text");
        let found = word_positions(text);
        if found != sample["positions"] {
            wrong.push(format!("{text:?} {}\n  {found}", sample["positions"]));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn reacts_like_the_ink_client() {
    let golden = golden();
    let now = golden["now"].as_i64().expect("time");
    let mut wrong = 0;
    for case in list(&golden["cases"]) {
        if let Err(difference) = widget::replay(case, now) {
            wrong += 1;
            if wrong <= 5 {
                eprintln!("{difference}\n");
            }
        }
    }
    assert_eq!(wrong, 0, "of {}", list(&golden["cases"]).len());
}
