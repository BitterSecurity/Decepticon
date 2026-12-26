//! `/blue`: the local observation sensor, its events and incidents.

pub mod coverage;
pub mod inbox;
pub mod launch;
mod process;
pub mod service;

pub use service::blue_monitor_ready;

use serde_json::{Value, json};

use super::types::{Command, CommandContext, LocalCommand, first_token};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::js;
use crate::utils::blue_text::blue_display_text;
use coverage::{assess_blue_coverage, enrolled_log_source, status};
use launch::{blue_up, run_compose, run_engagement_cli};
use service::{query_monitor, query_sensor, read_sensor_state};

const ACTIONS: [&str; 14] = [
    "inbox",
    "bookmarks",
    "bookmark",
    "unbookmark",
    "status",
    "verify",
    "sources",
    "events",
    "incidents",
    "metrics",
    "up",
    "engagement",
    "analyze",
    "stop",
];

pub const BLUE: Command = Command {
    name: "blue",
    description: "Review Blue incidents and manage the local sensor",
    aliases: &[],
    argument_hint: Some(
        "<inbox|bookmarks|bookmark|unbookmark|status|verify|sources|events|incidents|metrics|up|engagement|analyze|stop>",
    ),
    is_hidden: false,
    complete: Some(|_, args| first_token(&ACTIONS, args)),
    execute: |args, context| {
        Box::pin(async move {
            if let Err(error) = run(js::trim(&args), &*context).await {
                context.add_system_event(&format!("Blue sensor: {}", error.message));
            }
        })
    },
};

async fn run(args: &str, context: &dyn CommandContext) -> Result<()> {
    let parts = js::split_space(args);
    let (action, value) = (parts[0], parts.get(1).copied().unwrap_or_default());
    let host = context.host();
    let message = match action {
        "inbox" | "bookmarks" | "bookmark" | "unbookmark" => {
            context
                .run_local_command(LocalCommand::BlueInbox, args.into())
                .await;
            return Ok(());
        }
        "up" => return blue_up(args, context).await,
        "engagement" => engagement(host, &parts[1..]).await?,
        "stop" | "down" => {
            run_compose(host, &["down"], host.env.pairs(), false).await?;
            "Blue sensor stopped. Stored events and bodies remain in Docker volumes.".into()
        }
        "status" => status(host).await?,
        "sources" => sources(host, value).await?,
        "verify" => {
            let (source, metrics) =
                futures::try_join!(enrolled_log_source(host), query_sensor(host, "/metrics"))?;
            assess_blue_coverage(&source, &metrics).join("\n")
        }
        "metrics" => {
            let sensor = query_sensor(host, "/metrics").await?;
            let monitor = query_monitor(host, "/metrics").await?;
            js::stringify_pretty(&json!({ "sensor": sensor, "monitor": monitor }))
        }
        "incidents" => incidents(host, value).await?,
        "events" => events(host, value).await?,
        "analyze" => return analyze(context).await,
        _ => {
            return Err(Error::new(
                "Usage: /blue inbox [incident-id] | bookmarks | bookmark <incident-id> | unbookmark <incident-id> | up 127.0.0.1:3000 [--logs /absolute/host/logs] | status | verify | sources [1-100] | events [1-100] | incidents [1-100] | metrics | analyze | stop",
            ));
        }
    };
    context.add_system_event(&message);
    Ok(())
}

/// Preview the configuration; only `--confirm` writes it.
async fn engagement(host: &Host, args: &[&str]) -> Result<String> {
    if args.first() != Some(&"create") {
        return Err(Error::new(
            "Usage: /blue engagement create --label <label> --target 127.0.0.1:3000 [--logs /absolute/host/logs] [--rules file.jsonl] [--confirm]",
        ));
    }
    let mut command = vec!["blue-engagement".to_owned(), "create".into()];
    command.extend(
        args[1..]
            .iter()
            .filter(|arg| **arg != "--confirm")
            .map(|arg| (*arg).to_owned()),
    );
    if args.contains(&"--confirm") {
        return run_engagement_cli(host, command).await;
    }
    command.push("--dry-run".into());
    let preview = run_engagement_cli(host, command).await?;
    Ok(format!(
        "Resolved Blue configuration (not written yet):\n{preview}\nRe-run with --confirm to write it."
    ))
}

/// `Number(text)` limited to a page size; 20 by default.
fn count(text: &str, label: &str) -> Result<u64> {
    if text.is_empty() {
        return Ok(20);
    }
    let value = js::to_number(text);
    if value.fract() == 0.0 && (1.0..=100.0).contains(&value) {
        return Ok(value as u64);
    }
    Err(Error::new(format!(
        "{label} count must be between 1 and 100"
    )))
}

fn rows<'a>(page: &'a Value, name: &str) -> Result<&'a [Value]> {
    let undefined = || Error::type_error("Cannot read properties of undefined (reading 'length')");
    Ok(page[name].as_array().ok_or_else(undefined)?.as_slice())
}

fn field(row: &Value, name: &str) -> String {
    row.get(name).map_or_else(|| "undefined".into(), js::string)
}

async fn sources(host: &Host, value: &str) -> Result<String> {
    let count = count(value, "Source")?;
    let page = query_sensor(host, &format!("/sources?limit={count}")).await?;
    let sources = rows(&page, "sources")?;
    if sources.is_empty() {
        return Ok("No target or proxy file has delivered an event yet. Produce a real target event, then check again.".into());
    }
    let line = |source: &Value| {
        let show = |name| field(source, name);
        format!(
            "{} {} events={} last={} seq={}",
            show("source"),
            show("sensor_file"),
            show("events_retained"),
            show("last_received_at"),
            show("latest_seq")
        )
    };
    let lines: Vec<String> = sources.iter().map(line).collect();
    let more = if js::truthy(&page["has_more"]) {
        "\nMore sources exist; increase the limit."
    } else {
        ""
    };
    Ok(lines.join("\n") + more)
}

async fn incidents(host: &Host, value: &str) -> Result<String> {
    let count = count(value, "Incident")?;
    let path = format!("/incidents?limit={count}");
    let sensor = async { Ok(read_sensor_state(host).await) };
    let (page, sensor) = futures::try_join!(query_monitor(host, &path), sensor)?;
    let line = |incident: &Value| {
        let show = |name, max| blue_display_text(incident[name].as_str().unwrap_or_default(), max);
        format!(
            "{} {} {} event={} analysis={}",
            show("id", 128),
            show("severity", 24),
            show("rule_id", 80),
            field(incident, "event_seq"),
            show("analysis_state", 48)
        )
    };
    let lines: Vec<String> = rows(&page, "incidents")?
        .iter()
        .take(count as usize)
        .map(line)
        .collect();
    let listing = if lines.is_empty() {
        "No stored Blue incidents returned. This does not establish observation coverage.".into()
    } else {
        lines.join("\n")
    };
    Ok(format!("Blue monitor: connected · {sensor}\n{listing}"))
}

fn event_line(event: &Value) -> String {
    let show = |name: &str, fallback: &str| match &event[name] {
        Value::Null => fallback.to_owned(),
        value => js::string(value),
    };
    let (seq, time) = (field(event, "seq"), show("occurred_at", ""));
    if event["event_type"] == "http_access" {
        let request = [show("method", ""), show("path", ""), show("status", "")].join(" ");
        return format!(
            "{seq} {time} {request} body={}",
            show("request_body_status", "none")
        );
    }
    format!(
        "{seq} {time} {} {}",
        show("event_type", "log"),
        show("message", "")
    )
}

async fn events(host: &Host, value: &str) -> Result<String> {
    let count = count(value, "Event")?;
    let latest = query_sensor(host, "/metrics").await?["latest_seq"]
        .as_f64()
        .unwrap_or(f64::NAN);
    let after = if latest.is_nan() {
        latest
    } else {
        (latest - count as f64).max(0.0)
    };
    let page = query_sensor(
        host,
        &format!("/events?after={}&limit={count}", js::number(after)),
    )
    .await?;
    let lines: Vec<String> = rows(&page, "events")?.iter().map(event_line).collect();
    Ok(if lines.is_empty() {
        "No Blue events yet.".into()
    } else {
        lines.join("\n")
    })
}

async fn analyze(context: &dyn CommandContext) -> Result<()> {
    query_monitor(context.host(), "/metrics").await?;
    if !context.select_assistant("autobot").await {
        return Ok(());
    }
    context.host().set_assistant_override("autobot");
    context.add_system_event("Blue Cell is investigating live target events. The automatic monitor continues independently; use /mode red to return.");
    context.submit("Inspect the latest local target telemetry with blue_sensor_scan, investigate noteworthy events with blue_sensor_body when useful, and report evidence, uncertainty, and immediate defensive actions.");
    Ok(())
}
