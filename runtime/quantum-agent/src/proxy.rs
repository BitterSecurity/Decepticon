//! Caido proxy tools. Each runs the Caido CLI (`CAIDO_CLI`, default `caido`) on
//! this host and returns its JSON output.

use std::io::ErrorKind;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::python_file::decode_utf8;
use crate::python_object::codec::{self, pretty};
use crate::python_object::{Dict, Py, dict};
use crate::python_tool::{os_error, parameters_schema, python_error, strip, text_arg};
use crate::python_value::int_text;
use crate::python_value::python_repr_str;

const DEFAULT_CLI: &str = "caido";
const DEFAULT_TIMEOUT_SECONDS: i64 = 30;
const MAX_REASON: usize = 512;

struct Caido {
    cli: String,
    timeout_seconds: i64,
}

/// `Refused` becomes an error reply that the model can react to.
enum Failure {
    Refused(String),
    Raised(Fail),
}

impl From<Fail> for Failure {
    fn from(error: Fail) -> Self {
        Self::Raised(error)
    }
}

/// Python `shlex.join(argv)`.
fn shell_line(argv: &[&str]) -> String {
    let is_plain = |ch: char| ch.is_ascii_alphanumeric() || "_@%+=:,./-".contains(ch);
    let words: Vec<String> = argv
        .iter()
        .map(|word| {
            if !word.is_empty() && word.chars().all(is_plain) {
                (*word).to_owned()
            } else {
                format!("'{}'", word.replace('\'', "'\"'\"'"))
            }
        })
        .collect();
    words.join(" ")
}

/// Python's text mode: UTF-8, with every line ending as `\n`.
fn output_text(data: &[u8]) -> Result<String, Fail> {
    Ok(decode_utf8(data)?.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The exit code, or minus the signal that ended the process.
fn return_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return -signal;
    }
    status.code().unwrap_or(-1)
}

impl Caido {
    fn from_env(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            cli: get("CAIDO_CLI").unwrap_or_else(|| DEFAULT_CLI.into()),
            timeout_seconds: get("CAIDO_TIMEOUT_SECONDS")
                .and_then(|text| int_text(&text).ok())
                .unwrap_or(DEFAULT_TIMEOUT_SECONDS),
        }
    }

    fn start_failure(&self, error: std::io::Error) -> Failure {
        let (kind, text) = match error.kind() {
            ErrorKind::NotFound => {
                return Failure::Refused(format!("Caido CLI not found: {}", self.cli));
            }
            ErrorKind::PermissionDenied => ("PermissionError", "[Errno 13] Permission denied"),
            ErrorKind::NotADirectory => ("NotADirectoryError", "[Errno 20] Not a directory"),
            _ => return Failure::Raised(os_error(error)),
        };
        let message = format!("{text}: {}", python_repr_str(&self.cli));
        Failure::Raised(python_error(kind, message))
    }

    async fn run(&self, arguments: &[&str]) -> Result<Py, Failure> {
        if self.cli.is_empty() {
            let denied = std::io::Error::from(ErrorKind::PermissionDenied);
            return Err(self.start_failure(denied));
        }
        let argv: Vec<&str> = std::iter::once(self.cli.as_str())
            .chain(arguments.iter().copied())
            .collect();
        if argv.iter().any(|word| word.contains('\0')) {
            return Err(Failure::Raised(python_error(
                "ValueError",
                "embedded null byte",
            )));
        }
        let child = Command::new(&self.cli)
            .args(arguments)
            .stdin(Stdio::inherit())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| self.start_failure(error))?;
        let limit = Duration::from_secs(u64::try_from(self.timeout_seconds).unwrap_or(0));
        let output = tokio::time::timeout(limit, child.wait_with_output())
            .await
            .map_err(|_| {
                Failure::Refused(format!(
                    "Caido CLI timed out after {}s: {}",
                    self.timeout_seconds,
                    shell_line(&argv)
                ))
            })?
            .map_err(os_error)?;
        let (stdout, stderr) = (output_text(&output.stdout)?, output_text(&output.stderr)?);
        let (stdout, stderr) = (strip(&stdout), strip(&stderr));
        let code = return_code(output.status);
        if code != 0 {
            let reason = if stderr.is_empty() { stdout } else { stderr };
            let reason: String = reason.chars().take(MAX_REASON).collect();
            return Err(Failure::Refused(format!(
                "Caido CLI exited {code}: {reason}"
            )));
        }
        parse_output(stdout)
    }
}

fn parse_output(stdout: &str) -> Result<Py, Failure> {
    if stdout.is_empty() {
        return Ok(Py::Dict(Dict::new()));
    }
    match codec::loads(stdout) {
        Ok(data) => Ok(data),
        Err(error) if codec::is_decode_error(&error) => Ok(dict([("raw", stdout.into())])),
        Err(error) => Err(Failure::Raised(error)),
    }
}

/// The CLI arguments of a tool call. Options are left out when they are empty.
fn arguments(tool: &str, args: &Map<String, Value>) -> Result<Vec<String>, Fail> {
    let text = |name: &str| text_arg(args, name, "");
    let limit = args
        .get("limit")
        .map_or_else(|| "50".into(), |limit| Py::from(limit).text());
    let (fixed, options): (Vec<&str>, &[(&str, &str)]) = match tool {
        "proxy_list_requests" => (
            vec!["requests", "list", "--limit", &limit, "--json"],
            &[("--project", "project"), ("--filter", "filter")],
        ),
        "proxy_view_request" => (vec!["requests", "view", text("request_id"), "--json"], &[]),
        "proxy_send_request" => {
            let (method, url) = (text("method"), text("url"));
            (
                vec![
                    "requests", "send", "--method", method, "--url", url, "--json",
                ],
                &[("--headers", "headers_json"), ("--body", "body")],
            )
        }
        "proxy_repeat_request" => (
            vec!["requests", "repeat", text("request_id"), "--json"],
            &[("--mutations", "mutations_json")],
        ),
        "proxy_scope_rules" => (
            vec!["scope", text_arg(args, "action", "list"), "--json"],
            &[
                ("--in-scope", "in_scope"),
                ("--out-of-scope", "out_of_scope"),
            ],
        ),
        "proxy_list_sitemap" => (
            vec!["sitemap", "list", "--json"],
            &[("--project", "project")],
        ),
        "proxy_view_sitemap_entry" => (vec!["sitemap", "view", text("entry_id"), "--json"], &[]),
        _ => return Err(python_error("ValueError", format!("unknown tool: {tool}"))),
    };
    let mut argv: Vec<String> = fixed.into_iter().map(str::to_owned).collect();
    for (option, name) in options {
        if !text(name).is_empty() {
            argv.extend([(*option).to_owned(), text(name).to_owned()]);
        }
    }
    Ok(argv)
}

async fn call(caido: &Caido, tool: &str, args: &Map<String, Value>) -> Result<String, Fail> {
    let argv = arguments(tool, args)?;
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    match caido.run(&argv).await {
        Ok(data) => Ok(pretty(&data)),
        Err(Failure::Refused(reason)) => Ok(pretty(&dict([("error", reason.into())]))),
        Err(Failure::Raised(error)) => Err(error),
    }
}

/// Reads one setting, by the name of its environment variable.
type Setting = fn(&str) -> Option<String>;

fn proxy_tool(
    setting: Setting,
    name: &'static str,
    description: &str,
    parameters: &[(&str, Option<Value>)],
) -> ToolRef {
    tool_fn(
        name,
        description,
        parameters_schema(parameters),
        move |args, _runtime| async move {
            let caido = Caido::from_env(setting);
            call(&caido, name, &args).await.map(Value::String)
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    tools_with(|name| std::env::var(name).ok())
}

fn tools_with(setting: Setting) -> Vec<ToolRef> {
    let mut tools = request_tools(setting);
    tools.extend(project_tools(setting));
    tools
}

fn request_tools(setting: Setting) -> Vec<ToolRef> {
    vec![
        proxy_tool(
            setting,
            "proxy_list_requests",
            "List captured HTTP requests from Caido's traffic history.\n\nArgs:\n    project: Optional Caido project ID to scope the listing.\n    limit: Maximum number of recent requests to return (default 50).\n    filter: Optional Caido filter expression (e.g. ``host=target.example``).",
            &[
                ("project", Some(json!(""))),
                ("limit", Some(json!(50))),
                ("filter", Some(json!(""))),
            ],
        ),
        proxy_tool(
            setting,
            "proxy_view_request",
            "View a single captured HTTP request by id (full headers + body).",
            &[("request_id", None)],
        ),
        proxy_tool(
            setting,
            "proxy_send_request",
            "Send a one-off HTTP request through Caido and capture the response.\n\nArgs:\n    method: HTTP verb, e.g. ``GET`` / ``POST``.\n    url: Absolute target URL.\n    headers_json: Optional JSON object of header name -> value.\n    body: Optional request body string.",
            &[
                ("method", None),
                ("url", None),
                ("headers_json", Some(json!(""))),
                ("body", Some(json!(""))),
            ],
        ),
        proxy_tool(
            setting,
            "proxy_repeat_request",
            "Replay an existing captured request, optionally mutating fields.\n\nArgs:\n    request_id: Id of the captured request to replay.\n    mutations_json: Optional JSON object describing mutations\n        (e.g. ``{\"headers\": {\"X-User\": \"admin\"}, \"path\": \"/admin\"}``).",
            &[("request_id", None), ("mutations_json", Some(json!("")))],
        ),
    ]
}

fn project_tools(setting: Setting) -> Vec<ToolRef> {
    vec![
        proxy_tool(
            setting,
            "proxy_scope_rules",
            "Read or update Caido scope (in-scope / out-of-scope host patterns).\n\nArgs:\n    action: ``list`` (read) or ``set`` (replace) or ``add`` (append).\n    in_scope: Comma-separated host / CIDR patterns to include.\n    out_of_scope: Comma-separated patterns to exclude.",
            &[
                ("action", Some(json!("list"))),
                ("in_scope", Some(json!(""))),
                ("out_of_scope", Some(json!(""))),
            ],
        ),
        proxy_tool(
            setting,
            "proxy_list_sitemap",
            "List sitemap entries discovered by Caido for the current project.",
            &[("project", Some(json!("")))],
        ),
        proxy_tool(
            setting,
            "proxy_view_sitemap_entry",
            "View a single sitemap entry (URL + parameter inventory) by id.",
            &[("entry_id", None)],
        ),
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::python_tool::parity;

    const FAKE_CLI: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/parity-units/fake_caido.sh"
    );

    #[tokio::test]
    async fn proxy_tools_match_the_recorded_cli_runs() {
        let recorded: Value =
            serde_json::from_str(include_str!("../fixtures/parity-units/caido.json")).unwrap();
        parity::assert_specs_match(&recorded, &tools());
        for case in recorded["cases"].as_array().unwrap() {
            let caido = Caido::from_env(|name| {
                let value = case["env"].get(name)?.as_str()?;
                Some(value.replace("CLI", FAKE_CLI))
            });
            let tool = case["tool"].as_str().unwrap();
            let reply = match call(&caido, tool, case["args"].as_object().unwrap()).await {
                Ok(text) => json!({"text": text.replace(FAKE_CLI, "CLI")}),
                Err(Fail::Py(kind, message)) => {
                    json!({"raises": [kind, message.replace(FAKE_CLI, "CLI")]})
                }
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(reply, case["reply"], "{}", case["name"]);
        }
    }

    #[tokio::test]
    async fn graph_call_runs_the_cli() {
        let tools = tools_with(|name| (name == "CAIDO_CLI").then(|| FAKE_CLI.to_owned()));
        let args = json!({"request_id": "warn"});
        let reply = parity::invoke_in_graph(tools, "proxy_view_request", args, None).await;
        assert!(reply.contains("\"ok\": true"), "{reply}");
    }
}
