//! The command around the gate: reads the corpus, writes what passed, and
//! writes the rest to the quarantine file.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use reqwest::Method;

use super::{CLEAN, Limits, Model, redact_trajectory};
use crate::cli::Console;
use crate::cli::argparse::{Argument, Kind, Parsed, Parser, int};
use crate::python_file::{decode_utf8, os_fail, read_bytes, universal_newlines};
use crate::python_object::codec::{loads, loads_bytes, one_line};
use crate::python_object::{Py, dict, type_error};
use crate::python_tool::{os_error, python_error, strip};
use crate::telemetry_corpus::http::Http;
use crate::telemetry_corpus::{finish, written};

const TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MODEL: &str = "auth/claude-haiku-4-5";
const MAX_TOKENS: usize = 8000;

static PARSER: Parser = Parser {
    prog: "telemetry_redact_corpus",
    help: include_str!("help.txt"),
    arguments: &[
        Argument::option("src", &["--in"]),
        Argument::option("out", &["--out"]),
        Argument::option("quarantine", &["--quarantine"]),
        Argument::option("limit", &["--limit"]).kind(Kind::Int),
        Argument::option("workers", &["--workers"]).kind(Kind::Int),
        Argument::option("window_workers", &["--window-workers"]).kind(Kind::Int),
        Argument::option("window", &["--window"]).kind(Kind::Int),
        Argument::flag("self_test", &["--self-test"]),
    ],
    commands: None,
};

/// Runs one command line and gives its exit code.
pub async fn run(
    args: &[String],
    console: &mut Console<'_>,
    input: &mut dyn Read,
) -> io::Result<u8> {
    let args = match console.parse(&PARSER, args)? {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    if args.is_set("self_test") {
        let result = self_test(console).await;
        return finish(result, console);
    }
    let url = console.variable("DECEPTICON_LLM__PROXY_URL");
    let key = console.variable("DECEPTICON_LLM__PROXY_API_KEY");
    let (Some(url), Some(key)) = (url, key) else {
        let message = "set DECEPTICON_LLM__PROXY_URL and DECEPTICON_LLM__PROXY_API_KEY.";
        return console.fail(message, 2);
    };
    let name = console.env.get("REDACT_MODEL");
    let model = ChatModel {
        http: Http::new(key, TIMEOUT).ok(),
        url: format!("{}/v1/chat/completions", url.trim_end_matches('/')),
        name: name.map_or(DEFAULT_MODEL, String::as_str).to_owned(),
    };
    let result = process(&args, console, input, model).await;
    finish(result, console)
}

/// One chat completion per window through the LLM proxy.
struct ChatModel {
    /// Nothing if the key cannot be sent; then every trajectory is quarantined.
    http: Option<Http>,
    url: String,
    name: String,
}

impl Model for ChatModel {
    async fn ask(&self, prompt: &'static str, window: &str) -> Result<Py, Fail> {
        let message =
            |role: &str, content: &str| dict([("role", role.into()), ("content", content.into())]);
        let messages = vec![message("system", prompt), message("user", window)];
        let body = dict([
            ("model", self.name.as_str().into()),
            ("messages", messages.into()),
            ("response_format", dict([("type", "json_object".into())])),
            ("max_tokens", MAX_TOKENS.into()),
        ]);
        let http = self.http.as_ref();
        let http = http.ok_or_else(|| python_error("ValueError", "Invalid header value"))?;
        let reply = http.send(Method::POST, &self.url, Some(&body)).await?;
        let choice = loads_bytes(&reply)?.item("choices")?.first()?;
        choice.item("message")?.item("content").cloned()
    }
}

/// `trajectories[:limit]`, where a negative limit leaves out the last ones.
fn limited(mut trajectories: Vec<Py>, limit: Option<i64>) -> Vec<Py> {
    if let Some(limit) = limit {
        let count = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
        let end = if limit < 0 {
            trajectories.len().saturating_sub(count)
        } else {
            count
        };
        trajectories.truncate(end);
    }
    trajectories
}

fn trajectories(args: &Parsed, input: &mut dyn Read) -> Result<Vec<Py>, Fail> {
    let content = match args.get("src").filter(|src| *src != "-") {
        Some(src) => read_bytes(Path::new(src))?,
        None => {
            let mut content = Vec::new();
            input.read_to_end(&mut content).map_err(os_error)?;
            content
        }
    };
    let trajectories = universal_newlines(decode_utf8(&content)?)
        .split_inclusive('\n')
        .filter(|line| !strip(line).is_empty())
        .map(loads)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(limited(trajectories, args.get("limit").and_then(int)))
}

fn create(path: &str) -> Result<File, Fail> {
    File::create(path).map_err(|error| os_fail(&error, Path::new(path)))
}

#[derive(Default)]
struct Tally {
    kept: usize,
    reasons: IndexMap<&'static str, usize>,
}

impl Tally {
    fn dropped(&self) -> usize {
        self.reasons.values().sum()
    }
}

async fn process(
    args: &Parsed,
    console: &mut Console<'_>,
    input: &mut dyn Read,
    model: ChatModel,
) -> Result<u8, Fail> {
    let number = |name: &str, default| args.get(name).and_then(int).unwrap_or(default);
    let trajectories = trajectories(args, input)?;
    let mut out = match args.get("out").filter(|out| *out != "-") {
        Some(path) => Some(create(path)?),
        None => None,
    };
    let quarantine = args.get("quarantine").filter(|path| !path.is_empty());
    let mut quarantine = quarantine.map(create).transpose()?;
    let workers = usize::try_from(number("workers", 4))
        .ok()
        .filter(|workers| *workers > 0)
        .ok_or_else(|| python_error("ValueError", "max_workers must be greater than 0"))?;
    let limits = Limits {
        window: number("window", 24_000),
        workers: number("window_workers", 4),
    };
    let mut tally = Tally::default();
    let results = trajectories
        .iter()
        .map(|trajectory| redact_trajectory(trajectory, &limits, &model));
    let mut results = futures::stream::iter(results).buffer_unordered(workers);
    let mut done = 0;
    while let Some((redacted, verdict)) = results.next().await {
        done += 1;
        let out: &mut dyn Write = match &mut out {
            Some(file) => file,
            None => console.out,
        };
        record(redacted, verdict, out, quarantine.as_mut(), &mut tally)?;
        if done % 10 == 0 || done == trajectories.len() {
            let (total, kept, dropped) = (trajectories.len(), tally.kept, tally.dropped());
            written(writeln!(
                console.err,
                "  {done}/{total} — {kept} kept / {dropped} quarantined"
            ))?;
        }
    }
    summary(&tally, console)?;
    Ok(0)
}

/// Only a clean trajectory goes to `out`.
fn record(
    redacted: Py,
    verdict: &'static str,
    out: &mut dyn Write,
    quarantine: Option<&mut File>,
    tally: &mut Tally,
) -> Result<(), Fail> {
    if verdict == CLEAN {
        written(writeln!(out, "{}", one_line(&redacted, false)))?;
        tally.kept += 1;
        return written(out.flush());
    }
    let reason = verdict.split(':').next().unwrap_or(verdict);
    *tally.reasons.entry(reason).or_default() += 1;
    if let Some(file) = quarantine {
        let kind = redacted.type_name();
        let Py::Dict(mut fields) = redacted else {
            let message = format!("'{kind}' object is not a mapping");
            return Err(type_error(&message));
        };
        fields.insert("_quarantine_reason".into(), verdict.into());
        written(writeln!(file, "{}", one_line(&Py::Dict(fields), false)))?;
    }
    Ok(())
}

fn summary(tally: &Tally, console: &mut Console<'_>) -> Result<(), Fail> {
    let (kept, dropped) = (tally.kept, tally.dropped());
    let total = kept + dropped;
    let rate = match total {
        0 => "0.0".to_owned(),
        total => format!("{:.1}", (100 * dropped) as f64 / total as f64),
    };
    written(writeln!(
        console.err,
        "{kept} kept, {dropped} quarantined ({rate}%) of {total}"
    ))?;
    let mut reasons: Vec<_> = tally.reasons.iter().collect();
    reasons.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    for (reason, count) in reasons {
        written(writeln!(console.err, "  {count:>4}  {reason}"))?;
    }
    Ok(())
}

/// Answers from a recorded case; a question it does not expect is an error.
pub(in crate::telemetry_corpus) struct Script(RefCell<VecDeque<Py>>);

impl Script {
    pub(in crate::telemetry_corpus) fn new(calls: &Py) -> Result<Self, Fail> {
        Ok(Self(RefCell::new(calls.items()?.into())))
    }

    pub(in crate::telemetry_corpus) fn is_finished(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

impl Model for Script {
    async fn ask(&self, prompt: &'static str, window: &str) -> Result<Py, Fail> {
        let call = self.0.borrow_mut().pop_front();
        let call = call.ok_or_else(|| python_error("AssertionError", "too many calls"))?;
        let name = if prompt == super::FIND_PROMPT {
            "find"
        } else {
            "verify"
        };
        if !call.item("prompt")?.is(name) || !call.item("window")?.is(window) {
            return Err(python_error("AssertionError", "unexpected call"));
        }
        call.item("answer").cloned()
    }
}

/// Runs the gate on synthetic replies, without configuration or requests.
async fn self_test(console: &mut Console<'_>) -> Result<u8, Fail> {
    for (index, line) in include_str!("self_test.jsonl").lines().enumerate() {
        let case = loads(line)?;
        let script = Script::new(case.item("calls")?)?;
        let limits = Limits {
            window: int(&case.item("window")?.text()).unwrap_or(0),
            workers: 1,
        };
        let given = case.item("trajectory")?;
        let (redacted, verdict) = redact_trajectory(given, &limits, &script).await;
        // A case without a changed trajectory must give back what it got.
        let expected = Some(case.item("redacted")?).filter(|redacted| **redacted != Py::None);
        let kept = case.item("verdict")?.is(verdict) && script.is_finished();
        if !kept || !redacted.equals(expected.unwrap_or(given)) {
            let message = format!("case {index} ended as {verdict}");
            return Err(python_error("AssertionError", message));
        }
    }
    written(writeln!(
        console.out,
        "self-test OK: deterministic masking; synthetic two-pass replies fail closed"
    ))?;
    Ok(0)
}
