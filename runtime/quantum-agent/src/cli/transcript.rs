//! `decepticon-cli export-transcript`: an engagement event log as Markdown.

use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, Datelike};
use serde_json::{Map, Value};

use super::argparse::{Argument, Parser, float};
use super::{Console, parse_or_return};
use crate::python_file::path_text;
use crate::python_json::loads;
use crate::python_tool::{strip, truthy};
use crate::python_value::text;

const NOT_FOUND: u8 = 1;

pub(super) static PARSER: Parser = Parser {
    prog: "decepticon-cli export-transcript",
    help: include_str!("help/export-transcript.txt"),
    arguments: &[
        Argument::positional("engagement_id"),
        Argument::option("output", &["--output"]),
        Argument::option("workspace", &["--workspace"]),
    ],
    commands: None,
};

pub(super) fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = parse_or_return!(console, &PARSER, args);
    let engagement = args.get("engagement_id").unwrap_or_default();
    let workspace = args.get("workspace").unwrap_or_else(|| {
        let workspace = console.variable("DECEPTICON_WORKSPACE");
        workspace.unwrap_or(".")
    });
    let path = Path::new(workspace)
        .join("engagements")
        .join(engagement)
        .join("events.jsonl");
    if !path.exists() {
        let path = path_text(&path.to_string_lossy());
        return console.fail(format!("engagement event log not found: {path}"), NOT_FOUND);
    }
    let log = match fs::read(&path) {
        Ok(log) => log,
        Err(error) => return console.fail(error, 1),
    };
    let transcript = render(engagement, &log);
    match args.get("output") {
        None => console.out.write_all(transcript.as_bytes())?,
        Some(output) => {
            if let Err(error) = write(Path::new(output), &transcript) {
                return console.fail(format!("{error}: {output}"), 1);
            }
        }
    }
    Ok(0)
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}

struct Event {
    at: f64,
    kind: String,
    agent: Value,
    payload: Value,
}

impl Event {
    /// Reads one line. Lines that hold no event are skipped, so a torn write
    /// does not hide the rest of the log.
    fn read(line: &[u8]) -> Option<Self> {
        let line = strip(std::str::from_utf8(line).ok()?);
        let Value::Object(mut fields) = loads(line).ok()? else {
            return None;
        };
        let at = match fields.get("ts") {
            None => 0.0,
            Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
            Some(Value::Number(number)) => number.as_f64()?,
            Some(Value::String(text)) => float(text)?,
            Some(_) => return None,
        };
        let mut take = |name: &str| fields.get_mut(name).map(Value::take);
        let empty = || Value::Object(Map::new());
        Some(Self {
            at,
            kind: take("type").map_or_else(String::new, |kind| text(&kind)),
            agent: take("agent").unwrap_or_default(),
            payload: take("payload").filter(truthy).unwrap_or_else(empty),
        })
    }

    /// The first of `names` in the payload that has content.
    fn first(&self, names: &[&str]) -> Option<String> {
        let mut values = names.iter().filter_map(|name| self.payload.get(name));
        values.find(|value| truthy(value)).map(text)
    }

    /// The payload without `names`. A payload that is not a map counts as empty.
    fn rest(&self, names: &[&str]) -> Value {
        let fields = self.payload.as_object().into_iter().flatten();
        let fields = fields.filter(|(name, _)| !names.contains(&name.as_str()));
        fields
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    fn time(&self) -> String {
        format_time(self.at)
    }

    fn started(&self) -> Vec<String> {
        const NAMES: [&str; 3] = ["name", "engagement", "target"];
        let mut lines = vec![format!("## Engagement started — {}", self.time())];
        let name = self.first(&NAMES);
        // Python keeps the name fields when the last of them is absent or null.
        let unnamed = name.is_none() && self.payload.get("target").is_none_or(Value::is_null);
        if let Some(name) = name {
            lines.push(format!("- **engagement:** {name}"));
        }
        let rest = self.rest(if unnamed { &[] } else { &NAMES });
        lines.extend(json_block(&rest));
        lines
    }

    fn turn(&self) -> Vec<String> {
        const TEXTS: [&str; 3] = ["content", "message", "text"];
        let agent = Some(&self.agent).filter(|agent| truthy(agent));
        let agent = agent.map_or_else(|| "agent".into(), text);
        let mut lines = vec![format!("### {agent} — {}", self.time())];
        match self.first(&TEXTS) {
            Some(content) => lines.push(content),
            None => lines.extend(json_block(&self.rest(&TEXTS))),
        }
        lines
    }

    fn tool_call(&self) -> Vec<String> {
        let mut lines = vec![self.tool_title("Tool call")];
        if let Some(block) = self.payload.get("args").and_then(json_block) {
            lines.push("Arguments:".into());
            lines.push(block);
        }
        lines
    }

    fn tool_result(&self) -> Vec<String> {
        let mut lines = vec![self.tool_title("Tool result")];
        let result = match self
            .payload
            .as_object()
            .and_then(|fields| fields.get("result"))
        {
            Some(result) => result.clone(),
            None => self.rest(&["tool"]),
        };
        let empty = result.is_null() || result.as_object().is_some_and(Map::is_empty);
        if !empty {
            lines.push(fenced(&result));
        }
        lines
    }

    fn tool_title(&self, title: &str) -> String {
        let tool = self.first(&["tool"]).unwrap_or_else(|| "tool".into());
        format!("#### {title}: `{tool}` — {}", self.time())
    }

    fn other(&self) -> Vec<String> {
        let kind = if self.kind.is_empty() {
            "event"
        } else {
            &self.kind
        };
        let agent = if truthy(&self.agent) {
            format!(" ({})", text(&self.agent))
        } else {
            String::new()
        };
        let mut lines = vec![format!("### {kind}{agent} — {}", self.time())];
        lines.extend(json_block(&self.payload));
        lines
    }

    fn render(&self) -> String {
        let lines = match self.kind.as_str() {
            "engagement.start" => self.started(),
            "engagement.end" => {
                let mut lines = vec![format!("## Engagement ended — {}", self.time())];
                lines.extend(json_block(&self.payload));
                lines
            }
            "agent.turn" => self.turn(),
            "tool.call" => self.tool_call(),
            "tool.result" => self.tool_result(),
            _ => self.other(),
        };
        lines.join("\n")
    }
}

/// Python `datetime.fromtimestamp`, which rounds to microseconds, or the plain
/// number when it is not a time in the years 1 to 9999.
fn format_time(seconds: f64) -> String {
    let whole = seconds.trunc();
    let micros = ((seconds - whole) * 1e6).round_ties_even();
    let whole = whole + (micros / 1e6).floor();
    let years = -62_135_596_800.0..=253_402_300_799.0;
    let time = years
        .contains(&whole)
        .then(|| DateTime::from_timestamp(whole as i64, 0))
        .flatten();
    match time {
        // Python does not pad a year below 1000.
        Some(time) => format!("{}-{}", time.year(), time.format("%m-%d %H:%M:%S UTC")),
        None => quantum_agent_harness::quantum_agent::pycompat::py_float(seconds),
    }
}

/// `value` with the keys of every map in order.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(map) => {
            let mut names: Vec<_> = map.keys().collect();
            names.sort();
            let fields = names.into_iter();
            fields
                .map(|name| (name.clone(), sorted(&map[name])))
                .collect()
        }
        scalar => scalar.clone(),
    }
}

fn fenced(value: &Value) -> String {
    format!("```json\n{:#}\n```", sorted(value))
}

fn json_block(value: &Value) -> Option<String> {
    truthy(value).then(|| fenced(value))
}

fn render(engagement: &str, log: &[u8]) -> String {
    let events = log.split(|byte| *byte == b'\n').filter_map(Event::read);
    let title = format!("# Engagement transcript: {engagement}");
    let blocks: Vec<_> = std::iter::once(title)
        .chain(events.map(|event| event.render()))
        .collect();
    blocks.join("\n\n") + "\n"
}
