//! `decepticon-cli schedule`: engagement runs on a cron of a LangGraph server.
//!
//! Port of `decepticon/cli/schedule.py` and `runtime/engagement_schedule.py`, with
//! the requests of `langgraph-sdk` 0.4.9.

#[cfg(test)]
mod tests;

use std::io;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Map, Value, json};

use super::argparse::{Argument, Kind, Parsed, Parser};
use super::{Console, parse_or_return};
use crate::httpx::{Body, Client, Flavor, Options, Response, header_list};
use crate::python_json::{dumps_ascii, loads_bytes, pretty_ascii};
use crate::python_object::{Py, error_line};
use crate::python_tool::{python_error, strip, truthy, type_name};
use crate::python_url::quote;
use crate::python_value::{get_or, iterate, no_attribute};

const DEFAULT_URL: &str = "http://localhost:2024";
/// Marks the schedules that this command made.
const TAG: &str = "decepticon_schedule";
const PAGE: usize = 100;
const CONNECT_RETRIES: u32 = 5;

const MODES: &[&str] = &["reassess", "campaign"];
const MULTITASK: &[&str] = &["reject", "enqueue", "interrupt", "rollback"];

pub(super) static PARSER: Parser = Parser {
    prog: "decepticon-cli schedule",
    help: include_str!("help/schedule.txt"),
    arguments: &[Argument::option("url", &["--url"])],
    commands: Some((
        "command",
        &[
            (
                "create",
                Parser {
                    prog: "decepticon-cli schedule create",
                    help: include_str!("help/schedule-create.txt"),
                    arguments: &[
                        Argument::option("assistant", &["--assistant"]).required(true),
                        Argument::option("schedule", &["--schedule"]).required(true),
                        Argument::option("prompt", &["--prompt"]).required(true),
                        Argument::option("mode", &["--mode"]).kind(Kind::Choice(MODES)),
                        Argument::option("engagement", &["--engagement"]),
                        Argument::option("workspace", &["--workspace"]),
                        Argument::option("thread", &["--thread"]),
                        Argument::option("multitask", &["--multitask"])
                            .kind(Kind::Choice(MULTITASK)),
                        Argument::option("end_time", &["--end-time"]),
                    ],
                    commands: None,
                },
            ),
            (
                "list",
                Parser {
                    prog: "decepticon-cli schedule list",
                    help: include_str!("help/schedule-list.txt"),
                    arguments: &[],
                    commands: None,
                },
            ),
            (
                "delete",
                Parser {
                    prog: "decepticon-cli schedule delete",
                    help: include_str!("help/schedule-delete.txt"),
                    arguments: &[Argument::positional("cron_id")],
                    commands: None,
                },
            ),
        ],
    )),
};

pub(super) async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = parse_or_return!(console, &PARSER, args);
    match execute(&args, console).await {
        Ok(text) => {
            writeln!(console.out, "{text}")?;
            Ok(0)
        }
        // Python ends with a traceback, whose last line is this.
        Err(error) => {
            writeln!(console.err, "{}", error_line(&error))?;
            Ok(1)
        }
    }
}

async fn execute(args: &Parsed, console: &Console<'_>) -> Result<String, Fail> {
    let server = Server::new(args, console)?;
    match args.command {
        Some("create") => Ok(pretty_ascii(&create(&server, args).await?)),
        Some("list") => Ok(pretty_ascii(&list(&server).await?)),
        _ => {
            let id = args.get("cron_id").unwrap_or_default();
            let path = format!("/runs/crons/{}", path_segment(id));
            server.send("DELETE", &path, None).await?;
            Ok(dumps_ascii(&json!({"deleted": id})))
        }
    }
}

/// One path segment. A segment of dots only is encoded too, because clients
/// remove `..` from a path.
fn path_segment(text: &str) -> String {
    let quoted = quote(text, "");
    if quoted.bytes().all(|byte| byte == b'.') {
        "%2E".repeat(quoted.len())
    } else {
        quoted
    }
}

struct Server {
    base: String,
    headers: Value,
    client: Client,
}

impl Server {
    fn new(args: &Parsed, console: &Console<'_>) -> Result<Self, Fail> {
        let default = console.env.get("DECEPTICON_API_URL");
        let default = default.map_or(DEFAULT_URL, String::as_str);
        let mut base = args.get("url").unwrap_or(default).to_owned();
        if !base.ends_with('/') {
            base.push('/');
        }
        let mut headers = json!({"User-Agent": "langgraph-sdk-py/0.4.9"});
        let names = ["LANGGRAPH", "LANGSMITH", "LANGCHAIN"];
        let mut keys = names
            .iter()
            .filter_map(|name| console.variable(&format!("{name}_API_KEY")));
        let key = keys.next().map(|key| {
            let key = strip(key).trim_matches('"');
            key.trim_matches('\'')
        });
        if let Some(key) = key.filter(|key| !key.is_empty()) {
            headers["x-api-key"] = key.into();
        }
        let options = Options {
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(300),
            verify: true,
            follow_redirects: false,
            flavor: Flavor::Async,
        };
        Ok(Self {
            base,
            headers,
            // The SDK brings its own transport, which ignores proxy variables.
            client: Client::with_env(options, Vec::new())?,
        })
    }

    async fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Fail> {
        let url = format!("{}{}", self.base, path.trim_start_matches('/'));
        let text = body.map(Value::to_string);
        let mut attempt = 0;
        let reply = loop {
            let body = match &text {
                Some(text) => Body::Json(text.clone()),
                None => Body::Raw(Vec::new()),
            };
            let headers = header_list(&Py::from(&self.headers));
            let reply = self.client.request(method, &url, headers, body).await;
            let failed = matches!(&reply, Err(error) if is_connect_error(error));
            if !failed || attempt == CONNECT_RETRIES {
                break reply?;
            }
            tokio::time::sleep(retry_delay(attempt)).await;
            attempt += 1;
        };
        if reply.status >= 400 {
            return Err(status_error(&reply));
        }
        if method == "DELETE" || reply.content.is_empty() {
            return Ok(Value::Null);
        }
        Ok(loads_bytes(&reply.content)?)
    }
}

fn is_connect_error(error: &Fail) -> bool {
    matches!(error.kind(), "ConnectError" | "ConnectTimeout")
}

/// No delay, then half a second that doubles.
fn retry_delay(attempt: u32) -> Duration {
    match attempt.checked_sub(1) {
        None => Duration::ZERO,
        Some(doubled) => Duration::from_millis(500) * 2u32.pow(doubled),
    }
}

/// The message in the body of an error reply.
fn error_message(body: &Value) -> Option<&str> {
    let text = |value: &'_ Value, names: &[&str]| {
        let found = names.iter().find(|name| {
            let text = value[**name].as_str();
            text.is_some_and(|text| !text.is_empty())
        });
        found.map(|name| (*name).to_owned())
    };
    if let Some(name) = text(body, &["message", "detail", "error"]) {
        return body[name].as_str();
    }
    let nested = &body["error"];
    let name = text(nested, &["message", "detail"])?;
    nested[name].as_str()
}

fn status_error(reply: &Response) -> Fail {
    let kind = match reply.status {
        400 => "BadRequestError",
        401 => "AuthenticationError",
        403 => "PermissionDeniedError",
        404 => "NotFoundError",
        409 => "ConflictError",
        422 => "UnprocessableEntityError",
        429 => "RateLimitError",
        500.. => "InternalServerError",
        _ => "APIStatusError",
    };
    let body = loads_bytes(&reply.content).unwrap_or_default();
    let reason = if reply.reason.is_empty() {
        "HTTP Error"
    } else {
        &reply.reason
    };
    let fallback = format!("{} {reason}", reply.status);
    python_error(kind, error_message(&body).unwrap_or(&fallback))
}

/// Python `value[key]`.
fn subscript(value: &Value, key: &str) -> Result<Value, Fail> {
    match value {
        Value::Object(map) => Ok(crate::python_tool::item(map, key)?.clone()),
        other => {
            let message = format!("'{}' object is not subscriptable", type_name(other));
            Err(python_error("TypeError", message))
        }
    }
}

/// Python `value.get(key)`.
fn get(value: &Value, key: &str) -> Result<Value, Fail> {
    let map = value
        .as_object()
        .ok_or_else(|| no_attribute(value, "get"))?;
    Ok(map.get(key).cloned().unwrap_or_default())
}

/// The request for a new schedule.
fn request(args: &Parsed, metadata: &Value) -> Value {
    let option = |name: &str| args.get(name).filter(|value| !value.is_empty());
    let prompt = args.get("prompt");
    let mut input = json!({"messages": [{"role": "user", "content": prompt}]});
    let mut configurable = Map::new();
    if let Some(workspace) = option("workspace") {
        input["workspace_path"] = workspace.into();
        configurable.insert("workspace_path".into(), workspace.into());
    }
    if let Some(engagement) = option("engagement") {
        configurable.insert("engagement_name".into(), engagement.into());
    }
    let mut body = json!({"schedule": args.get("schedule"), "input": input});
    if !configurable.is_empty() {
        body["config"] = json!({"configurable": configurable});
    }
    body["metadata"] = metadata.clone();
    body["assistant_id"] = args.get("assistant").into();
    body["multitask_strategy"] = args.get("multitask").unwrap_or("reject").into();
    body
}

async fn create(server: &Server, args: &Parsed) -> Result<Value, Fail> {
    let mode = args.get("mode").unwrap_or("reassess");
    let metadata = json!({TAG: {
        "mode": mode,
        "engagement": args.get("engagement"),
        "workspace_path": args.get("workspace"),
    }});
    let mut thread = Value::Null;
    if mode == "campaign" {
        thread = match args.get("thread") {
            Some(thread) => thread.into(),
            None => {
                let body = json!({"metadata": metadata});
                let created = server.send("POST", "/threads", Some(&body)).await?;
                subscript(&created, "thread_id")?
            }
        };
    }
    if args.get("end_time").is_some_and(|time| !time.is_empty()) {
        // The SDK wants a datetime here and Python gives it the text.
        let message = "'str' object has no attribute 'isoformat'";
        return Err(python_error("AttributeError", message));
    }
    let path = if mode == "campaign" {
        let thread = path_segment(&crate::python_value::text(&thread));
        format!("/threads/{thread}/runs/crons")
    } else {
        "/runs/crons".into()
    };
    let body = request(args, &metadata);
    let cron = server.send("POST", &path, Some(&body)).await?;
    let next = get(&cron, "next_run_date")?;
    Ok(json!({
        "cron_id": subscript(&cron, "cron_id")?,
        "mode": mode,
        "assistant_id": args.get("assistant"),
        "thread_id": thread,
        "next_run_date": next,
    }))
}

/// The schedule in a cron of the server, if this command made it.
fn read_cron(cron: &Value) -> Result<Option<Value>, Fail> {
    let metadata = get(cron, "metadata")?;
    if !truthy(&metadata) {
        return Ok(None);
    }
    let tag = get(&metadata, TAG)?;
    let (Some(tag), Some(fields)) = (tag.as_object(), cron.as_object()) else {
        return Ok(None);
    };
    let or_empty = |map, name| get_or(map, name, "".into());
    Ok(Some(json!({
        "cron_id": subscript(cron, "cron_id")?,
        "assistant_id": or_empty(fields, "assistant_id"),
        "schedule": or_empty(fields, "schedule"),
        "mode": or_empty(tag, "mode"),
        "engagement": tag.get("engagement"),
        "thread_id": fields.get("thread_id"),
        "next_run_date": fields.get("next_run_date"),
    })))
}

async fn list(server: &Server) -> Result<Value, Fail> {
    let mut schedules = Vec::new();
    let mut offset = 0;
    loop {
        let body = json!({"limit": PAGE, "offset": offset});
        let page = server
            .send("POST", "/runs/crons/search", Some(&body))
            .await?;
        let page = iterate(&page)?;
        for cron in &page {
            schedules.extend(read_cron(cron)?);
        }
        if page.len() < PAGE {
            return Ok(schedules.into());
        }
        offset += PAGE;
    }
}
