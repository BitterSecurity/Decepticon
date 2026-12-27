//! `decepticon-cli scan`: creates an engagement and runs it to its end.

use std::io;
use std::path::Path;
use std::time::Duration;

use chrono::Local;
use decepticon_quantum_runtime::cli::argparse::{Argument, Kind, Parser, int};
use decepticon_quantum_runtime::cli::{Console, USAGE, python};
use decepticon_quantum_runtime::engagement::scope::dead_targets;
use futures::StreamExt;
use quantum_agent_sdk::runs::RunOptions;
use quantum_agent_sdk::schema::{StreamMode, StreamModes};
use quantum_agent_sdk::threads::ThreadCreate;
use quantum_agent_sdk::{ApiKey, get_client};
use serde_json::{Value, json};

use crate::roe::{ProvisionError, materialize_blue_config, provision_in_stack};
use crate::workspace::BOUND_ENV;

const INTERNAL: u8 = 3;
const NETWORK_PREFIXES: [&str; 5] = ["http://", "https://", "git@", "git+", "ssh://"];

static PARSER: Parser = Parser {
    prog: "decepticon-cli scan",
    help: include_str!("../../cli/help/scan.txt"),
    arguments: &[
        Argument::option("target", &["--target", "-t"]),
        Argument::option("scan_mode", &["--scan-mode"]).kind(Kind::Choice(&["standard", "deep"])),
        Argument::option("instruction", &["--instruction"]),
        Argument::option("instruction_file", &["--instruction-file"]),
        Argument::flag("non_interactive", &["--non-interactive", "-n"]),
        Argument::option("langgraph_url", &["--langgraph-url"]),
        Argument::option("assistant", &["--assistant"]),
        Argument::option("engagement_name", &["--engagement-name"]),
        Argument::option("out_of_scope", &["--out-of-scope"]),
        Argument::option("timeout", &["--timeout"]).kind(Kind::Int),
        Argument::option("blue_target", &["--blue-target"]),
        Argument::option("blue_logs", &["--blue-logs"]),
        Argument::flag("verbose", &["--verbose", "-v"]),
    ],
    commands: None,
};

/// One scan as the orchestrator receives it.
struct Request<'a> {
    url: &'a str,
    assistant: &'a str,
    engagement: &'a str,
    workspace: &'a str,
    scan_mode: &'a str,
    targets: &'a [String],
    instruction: &'a str,
    /// Prints every run event.
    events: bool,
}

/// Runs a scan whose workspaces are below `runtime_root`.
pub(crate) async fn run(
    args: &[String],
    console: &mut Console<'_>,
    runtime_root: &Path,
) -> io::Result<u8> {
    let args = match console.parse(&PARSER, args)? {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    let targets = args.all("target");
    if let Some(message) = refuse_targets(targets) {
        return console.fail(message, USAGE);
    }
    let instruction = match instruction_text(args.get("instruction"), args.get("instruction_file"))
    {
        Ok(instruction) => instruction,
        Err((message, code)) => return console.fail(message, code),
    };
    let name = args.get("engagement_name").filter(|name| !name.is_empty());
    let engagement = name.map_or_else(default_name, str::to_owned);
    let out_of_scope = args.all("out_of_scope");
    let bound = console.variable(BOUND_ENV).unwrap_or_default();
    let provisioned =
        provision_in_stack(&engagement, targets, out_of_scope, runtime_root, bound).await;
    if !matches!(provisioned, Err(ProvisionError::Binding(_))) {
        for target in dead_targets(targets)
            .into_iter()
            .chain(dead_targets(out_of_scope))
        {
            let target = python::str_repr(target);
            let message = format!("dropping RoE target {target}: no DNS/IP target can match it");
            log(console, "WARNING decepticon_core.types.roe", &message)?;
        }
    }
    let workspace = match provisioned {
        Ok(workspace) => workspace,
        Err(ProvisionError::Binding(message) | ProvisionError::Scope(message)) => {
            return console.fail(message, USAGE);
        }
    };
    if let Some(target) = args.get("blue_target").filter(|target| !target.is_empty())
        && let Err(message) = materialize_blue_config(target)
    {
        writeln!(console.err, "RuntimeError: {message}")?;
        return Ok(1);
    }
    let url = console.env.get("DECEPTICON_API_URL").cloned();
    let url = url.unwrap_or_else(|| "http://localhost:2024".into());
    let scan_mode = args.get("scan_mode").unwrap_or("standard");
    let request = Request {
        url: args.get("langgraph_url").unwrap_or(&url),
        assistant: args.get("assistant").unwrap_or("decepticon"),
        engagement: &engagement,
        workspace: &workspace,
        scan_mode,
        targets,
        instruction: &instruction,
        events: args.is_set("non_interactive"),
    };
    let seconds = args
        .get("timeout")
        .and_then(int)
        .filter(|seconds| *seconds != 0);
    let seconds = seconds.unwrap_or(if scan_mode == "deep" { 14_400 } else { 3_600 });
    let limit = Duration::from_secs(u64::try_from(seconds).unwrap_or(0));
    let outcome = tokio::time::timeout(limit, dispatch(&request, console)).await;
    finish(outcome.unwrap_or_else(|_| Err(String::new())), console)
}

fn finish(outcome: Result<Value, String>, console: &mut Console<'_>) -> io::Result<u8> {
    match outcome {
        Ok(result) => {
            let message = format!("scan complete: {}", python::repr(&result));
            log(console, "INFO decepticon.cli.scan", &message)?;
            Ok(0)
        }
        Err(message) => {
            writeln!(console.err, "scan failed: {message}")?;
            Ok(INTERNAL)
        }
    }
}

/// Writes a line as Python's `logging` does.
fn log(console: &mut Console<'_>, source: &str, message: &str) -> io::Result<()> {
    let now = Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    writeln!(console.err, "{now} {source}: {message}")
}

/// The text of Python's exception for `error`.
fn describe(error: &quantum_agent_sdk::Error) -> String {
    use quantum_agent_sdk::Error;
    match error {
        Error::Api(refused) => refused.message.clone(),
        Error::Transport { message, .. } | Error::Decode(message) | Error::Value(message) => {
            message.clone()
        }
        other => other.to_string(),
    }
}

fn refuse_targets(targets: &[String]) -> Option<String> {
    if targets.is_empty() {
        return Some("at least one --target is required".into());
    }
    let is_path = |target: &&String| {
        let network = NETWORK_PREFIXES
            .iter()
            .any(|prefix| target.starts_with(prefix));
        !network && Path::new(if target.is_empty() { "." } else { target }).exists()
    };
    targets.iter().find(is_path).map(|target| {
        let target = python::str_repr(target);
        format!(
            "--target {target} looks like a filesystem path; the standalone code-scan entry was removed (issue #1059) — Decepticon engagements scope network assets, and in-engagement code analysis happens on source the operation obtains"
        )
    })
}

fn default_name() -> String {
    format!("scan-{}", Local::now().format("%Y%m%d-%H%M%S"))
}

/// Joins the instruction and the text of the instruction file, or gives an
/// error message with its exit code.
fn instruction_text(text: Option<&str>, file: Option<&str>) -> Result<String, (String, u8)> {
    let mut pieces = Vec::new();
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        pieces.push(python::strip(text).to_owned());
    }
    if let Some(file) = file {
        let bytes = python::read(file).map_err(|error| {
            (
                format!("failed to read --instruction-file {file}: {error}"),
                USAGE,
            )
        })?;
        let text = String::from_utf8(bytes).map_err(|error| (error.to_string(), 1))?;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        pieces.push(python::strip(&text).to_owned());
    }
    Ok(pieces.join("\n\n"))
}

fn run_options(request: &Request<'_>) -> RunOptions {
    let scope = json!({
        "targets": request.targets,
        "scope_mode": "full",
        "diff_files": [],
        "scan_mode": request.scan_mode,
        "instruction": request.instruction,
    });
    let attached = python::pretty_ascii(&scope);
    let content = format!(
        "Run a one-shot security scan. Scope and instructions are attached as JSON:\n\n{attached}"
    );
    RunOptions {
        input: Some(json!({
            "messages": [{"role": "user", "content": content}],
            "engagement_name": request.engagement,
            "workspace_path": request.workspace,
            "scan_scope": scope,
        })),
        config: Some(json!({"configurable": {
            "engagement_name": request.engagement,
            "workspace_path": request.workspace,
            "scan_mode": request.scan_mode,
        }})),
        stream_mode: Some(StreamModes::Many(vec![
            StreamMode::Values,
            StreamMode::Updates,
            StreamMode::Custom,
        ])),
        ..RunOptions::default()
    }
}

/// Creates a thread and follows one run on it to its end.
async fn dispatch(request: &Request<'_>, console: &mut Console<'_>) -> Result<Value, String> {
    let client = get_client(Some(request.url), ApiKey::FromEnv, None, None)
        .map_err(|error| describe(&error))?;
    let thread = client
        .threads
        .create(ThreadCreate {
            metadata: Some(json!({
                "engagement_name": request.engagement,
                "workspace_path": request.workspace,
                "assistantId": request.assistant,
            })),
            ..ThreadCreate::default()
        })
        .await
        .map_err(|error| describe(&error))?;
    let options = run_options(request);
    let mut stream = client
        .runs
        .stream(Some(&thread.thread_id), request.assistant, options);
    let (mut count, mut last) = (0, String::new());
    while let Some(part) = stream.next().await {
        let part = part.map_err(|error| describe(&error))?;
        count += 1;
        if request.events {
            let event = json!({"type": &part.event, "data": part.data});
            writeln!(console.out, "{}", python::dumps(&event))
                .and_then(|()| console.out.flush())
                .map_err(|error| error.to_string())?;
        }
        last = part.event;
    }
    Ok(json!({
        "thread_id": thread.thread_id,
        "last_event": last,
        "event_count": count,
    }))
}

#[cfg(test)]
mod tests;
