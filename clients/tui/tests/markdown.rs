//! Markdown output against recordings of the Ink client.
//!
//! `MARKDOWN_CASES` names another recording, for comparisons with more
//! documents than the repository keeps.

use decepticon_tui::env::Env;
use decepticon_tui::ui::Level;
use decepticon_tui::utils::markdown::{Options, render_markdown};
use serde_json::Value;

fn options(mode: &str, columns: Option<usize>) -> Options {
    let color = mode != "plain";
    Options {
        columns,
        styles: color,
        headings: color,
        tables: color,
        links: matches!(mode, "link" | "tmux"),
        tmux: mode == "tmux",
    }
}

#[test]
fn documents_look_like_the_original() -> Result<(), Box<dyn std::error::Error>> {
    let recorded = match std::env::var("MARKDOWN_CASES") {
        Ok(path) => std::fs::read_to_string(path)?,
        Err(_) => include_str!("golden/markdown.json").into(),
    };
    let cases: Vec<Value> = serde_json::from_str(&recorded)?;
    let mut failures = Vec::new();
    for case in &cases {
        let text = case["text"].as_str().ok_or("text")?;
        let columns = case["columns"].as_u64().map(usize::try_from).transpose()?;
        for mode in ["plain", "color", "link", "tmux"] {
            let expected = case[mode].as_str().ok_or("output")?;
            let actual = render_markdown(text, options(mode, columns));
            if actual != expected {
                failures.push(format!(
                    "{mode} {text:?}\n want {expected:?}\n got  {actual:?}"
                ));
                break;
            }
        }
    }
    let shown = failures.iter().take(12).cloned().collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{} of {} differ\n{}",
        failures.len(),
        cases.len(),
        shown.join("\n")
    );
    Ok(())
}

/// Every library decides on its own what the terminal can show.
#[test]
fn terminals_get_the_same_styles_as_in_the_original() -> Result<(), Box<dyn std::error::Error>> {
    let cases: Vec<Value> = serde_json::from_str(include_str!("golden/terminal_options.json"))?;
    let mut failures = Vec::new();
    for case in &cases {
        let pairs = case["env"].as_object().ok_or("env")?.iter();
        let pairs = pairs.map(|(name, value)| (name.clone(), value.as_str().unwrap_or("").into()));
        let env = Env::from_pairs(pairs.collect::<Vec<(String, String)>>());
        let args: Vec<String> = serde_json::from_value(case["args"].clone())?;
        let terminal = case["terminal"] == true;
        let actual = Options::detect(&env, &args, terminal);
        let actual = serde_json::json!({
            "level": Level::detect(&env, &args, terminal) as u8,
            "styles": actual.styles,
            "headings": actual.headings,
            "tables": actual.tables,
            "links": actual.links,
            "tmux": actual.tmux,
        });
        if actual != case["expected"] {
            failures.push(format!("{case}\n got {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}
