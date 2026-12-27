//! `decepticon-cli auth`: shows which provider credentials are set up. `doctor`
//! also fails when none can be used.

use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::argparse::{Argument, Kind, Parser};
use super::{Console, USAGE, parse_or_return};
use crate::auth_inventory::{AuthInventory, MethodStatus};
use crate::model_preflight::{SKIP_ENV, preflight_model_configuration};
use crate::python_file::read_text;
use crate::python_object::{Py, codec, error_text};
use crate::python_text::splitlines;
use crate::python_tool::strip;
use quantum_agent_harness::prelude::Fail;

pub(super) static PARSER: Parser = Parser {
    prog: "decepticon-cli auth",
    help: include_str!("help/auth.txt"),
    arguments: &[
        Argument::positional("command")
            .kind(Kind::Choice(&["status", "doctor"]))
            .required(false),
        Argument::flag("json", &["--json"]),
        Argument::option("env_file", &["--env-file"]),
        Argument::flag("no_env_file", &["--no-env-file"]),
    ],
    commands: None,
};

const GROUPS: [(&str, &str); 3] = [
    ("subscription", "Subscriptions (OAuth)"),
    ("api", "API keys"),
    ("local", "Local / custom endpoints"),
];

pub(super) async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = parse_or_return!(console, &PARSER, args);
    if !args.is_set("no_env_file") {
        let chosen = args.get("env_file").filter(|path| !path.is_empty());
        let path = match chosen {
            Some(path) => Some(PathBuf::from(path)),
            None => default_env_file(console),
        };
        match (path.filter(|path| path.exists()), chosen) {
            (Some(path), _) => load_env_file(&path, console),
            (None, Some(path)) => {
                return console.fail(format!("env file not found: {path}"), USAGE);
            }
            (None, None) => {}
        }
    }
    let inventory = match read_inventory(console)? {
        Ok(inventory) => inventory,
        Err(error) => {
            let error = error_text(&error);
            let message = format!("could not inspect auth configuration: {error}");
            return console.fail(message, USAGE);
        }
    };
    let report = if args.is_set("json") {
        render_json(&inventory)
    } else {
        render_text(&inventory)
    };
    writeln!(console.out, "{report}")?;
    match args.get("command") {
        Some("doctor") if inventory.any_active() => check_models(console).await,
        Some("doctor") => Ok(USAGE),
        _ => Ok(0),
    }
}

fn read_inventory(console: &mut Console<'_>) -> io::Result<Result<AuthInventory, Fail>> {
    let inventory = AuthInventory::read(&|name| console.env.get(name).cloned());
    for name in inventory.iter().flat_map(|found| &found.unknown_methods) {
        let message = format!("Unknown method in DECEPTICON_AUTH_PRIORITY: {name}");
        console.log("WARNING decepticon.llm.factory", &message)?;
    }
    Ok(inventory)
}

/// Reads the inventory again, as Python does, and checks the local servers.
async fn check_models(console: &mut Console<'_>) -> io::Result<u8> {
    let env: Vec<_> = console.env.clone().into_iter().collect();
    let report = match read_inventory(console)? {
        Ok(inventory) => preflight_model_configuration(&env, &inventory).await,
        Err(error) => Err(error),
    };
    let report = match report {
        Ok(report) => report,
        Err(Fail::Py("ModelPreflightError", message)) => {
            return console.fail(format!("model preflight failed: {message}"), USAGE);
        }
        Err(error) => {
            let message = format!("model preflight could not run: {}", error_text(&error));
            return console.fail(message, USAGE);
        }
    };
    if report.skipped {
        let message = format!("{SKIP_ENV} set; skipping model preflight endpoint checks");
        console.log("INFO    decepticon.llm.preflight", &message)?;
    } else {
        for warning in &report.warnings {
            console.log("WARNING decepticon.llm.preflight", warning)?;
        }
    }
    for warning in &report.warnings {
        writeln!(console.err, "warning: {warning}")?;
    }
    Ok(0)
}

fn default_env_file(console: &Console<'_>) -> Option<PathBuf> {
    let home = strip(console.variable("DECEPTICON_HOME").unwrap_or_default());
    let own = (!home.is_empty()).then(|| PathBuf::from(home).join(".env"));
    let user = console.env.get("HOME");
    let user = user.map(|home| PathBuf::from(home).join(".decepticon/.env"));
    [own, user].into_iter().flatten().find(|path| path.exists())
}

/// Sets the variables of a `.env` file that are not set yet. A file that
/// cannot be read sets none, as in Python.
fn load_env_file(path: &std::path::Path, console: &mut Console<'_>) {
    let Ok(text) = read_text(path) else {
        return;
    };
    for line in splitlines(&text) {
        let line = strip(line);
        if line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, strip);
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let (name, value) = (strip(name), strip(value));
        let value = value.trim_matches('"').trim_matches('\'');
        if !name.is_empty() {
            let slot = console.env.entry(name.to_owned());
            slot.or_insert_with(|| value.to_owned());
        }
    }
}

fn state(status: &MethodStatus) -> &'static str {
    match (status.active, status.configured) {
        (true, _) => "✓ active",
        (false, true) => "✓ idle  ",
        (false, false) => "·       ",
    }
}

fn render_text(inventory: &AuthInventory) -> String {
    let mut lines = vec![
        "Decepticon auth status".to_owned(),
        "=".repeat(22),
        String::new(),
    ];
    for (kind, heading) in GROUPS {
        lines.push(heading.into());
        for status in inventory
            .statuses
            .iter()
            .filter(|status| status.kind == kind)
        {
            lines.push(format!("  {}  {}", state(status), status.label));
            lines.push(format!("             {}", status.detail));
        }
        lines.push(String::new());
    }
    if inventory.any_active() {
        lines.push("Resolved fallback chain (priority order):".into());
        lines.push(format!("  {}", inventory.resolved_chain.join(" → ")));
    } else {
        lines.push("⚠ No usable credential detected.".into());
        lines.push("  Run `decepticon onboard` (or set an API key / subscription) — every".into());
        lines.push("  model call will 401 until at least one method is configured.".into());
    }
    let mut idle = inventory.configured_but_idle().peekable();
    if idle.peek().is_some() {
        lines.push(String::new());
        let heading = "⚠ Configured but NOT routed (add to DECEPTICON_AUTH_PRIORITY to use):";
        lines.push(heading.into());
        lines.extend(idle.map(|status| format!("  - {}  [{}]", status.label, status.method)));
    }
    lines.join("\n") + "\n"
}

fn render_json(inventory: &AuthInventory) -> String {
    let method = |status: &MethodStatus| {
        json!({
            "method": status.method,
            "kind": status.kind,
            "label": status.label,
            "env_var": status.env_var,
            "configured": status.configured,
            "in_priority": status.in_priority,
            "active": status.active,
            "detail": status.detail,
        })
    };
    let idle: Vec<_> = inventory
        .configured_but_idle()
        .map(|status| status.method)
        .collect();
    let methods: Vec<Value> = inventory.statuses.iter().map(method).collect();
    let report = json!({
        "any_active": inventory.any_active(),
        "priority_explicit": inventory.priority_explicit,
        "resolved_chain": inventory.resolved_chain,
        "configured_but_idle": idle,
        "methods": methods,
    });
    codec::indented(&Py::from(&report), false)
}

#[cfg(test)]
mod tests;
