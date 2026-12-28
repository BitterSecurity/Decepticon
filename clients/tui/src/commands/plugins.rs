//! `/plugins`: list or toggle agent bundles.

use serde_json::Value;

use super::types::{Command, CommandContext};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::js;
use crate::signal::AbortSignal;

const UNAVAILABLE: &str = "Bundle changes are unavailable in this Rust runtime.";
const NOT_IMPLEMENTED: &str = "Plugin graphs and runtime activation are not implemented yet.";

pub const PLUGINS: Command = Command {
    name: "plugins",
    description: "List or toggle agent plugin bundles",
    aliases: &["plugin", "플러그인"],
    argument_hint: Some("[enable|disable <bundle>]"),
    is_hidden: false,
    complete: None,
    execute: |args, context| Box::pin(async move { run(&args, &*context).await }),
};

async fn run(args: &str, context: &dyn CommandContext) {
    let parts: Vec<&str> = js::split_space(js::trim(args))
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    let action = parts
        .first()
        .map(|part| part.to_lowercase())
        .unwrap_or_default();
    let api = context.host().env.api_url();
    let message = match (action.as_str(), parts.get(1)) {
        ("", _) => list(context.host(), &api).await.unwrap_or_else(|error| {
            format!(
                "Could not reach plugin bundles API at {api}: {}\nIs the decepticon stack running?",
                error.message
            )
        }),
        ("enable" | "disable", None) => {
            format!("Missing bundle name. Try: /plugins {action} plugins")
        }
        ("enable" | "disable", Some(bundle)) => toggle(context.host(), &api, &action, bundle)
            .await
            .unwrap_or_else(|error| {
                format!("Failed to {action} bundle '{bundle}': {}", error.message)
            }),
        _ => format!(
            "Unknown subcommand '{action}'. Use /plugins, /plugins enable <name>, or /plugins disable <name>."
        ),
    };
    context.add_system_event(&message);
}

/// The response body, or an error carrying the server's `detail`.
async fn fetch_json(host: &Host, api: &str, request: Request) -> Result<Value> {
    let signal = AbortSignal::default();
    let response = host.fetch_api(request, api, &signal).await?;
    let (ok, status) = (response.ok(), response.status());
    let text = response.text().await?;
    if !ok {
        let detail = js::parse(&text)
            .ok()
            .map(|body| body["detail"].clone())
            .filter(js::truthy);
        let detail = detail.map_or(text, |detail| js::string(&detail));
        return Err(Error::new(format!("HTTP {status}: {detail}")));
    }
    js::parse(&text).map_err(Error::syntax)
}

async fn inventory(host: &Host, api: &str) -> Result<Value> {
    fetch_json(
        host,
        api,
        Request::get(format!("{api}/_decepticon/bundles")),
    )
    .await
}

fn strings(value: &Value) -> Result<Vec<String>> {
    let items = value.as_array().ok_or_else(|| {
        Error::type_error("Cannot read properties of undefined (reading 'length')")
    })?;
    Ok(items.iter().map(js::string).collect())
}

async fn list(host: &Host, api: &str) -> Result<String> {
    let data = inventory(host, api).await?;
    let bundles = data["bundles"]
        .as_array()
        .ok_or_else(|| Error::type_error("data.bundles is not iterable"))?;
    let mut lines = vec!["Available plugin bundles:".to_owned(), String::new()];
    for bundle in bundles {
        let graphs = strings(&bundle["graphs"])?;
        let mark = if js::truthy(&bundle["enabled"]) {
            "[on] "
        } else {
            "[off]"
        };
        lines.push(format!(
            "  {mark} {}  ({} graphs)",
            js::string(&bundle["name"]),
            graphs.len()
        ));
        lines.extend(graphs.iter().map(|graph| format!("         - {graph}")));
    }
    lines.push(String::new());
    let footer: &[&str] = if data["toggle_supported"] == false {
        &[UNAVAILABLE, NOT_IMPLEMENTED]
    } else {
        &[
            "Usage:",
            "  /plugins enable <name>    Activate the bundle (runtime, no restart)",
            "  /plugins disable <name>   Drop the bundle",
            "  /agent <orchestrator>     Switch active orchestrator after enabling",
            "",
            "Activations are runtime-only. To persist across `decepticon restart`,",
            "set DECEPTICON_PLUGINS in ~/.decepticon/.env (e.g. standard,plugins).",
        ]
    };
    lines.extend(footer.iter().map(|line| (*line).to_owned()));
    Ok(lines.join("\n"))
}

async fn toggle(host: &Host, api: &str, action: &str, bundle: &str) -> Result<String> {
    if inventory(host, api).await?["toggle_supported"] == false {
        return Ok(format!("{UNAVAILABLE} {NOT_IMPLEMENTED}"));
    }
    let url = format!(
        "{api}/_decepticon/bundles/{}/{action}",
        js::encode_uri_component(bundle)
    );
    let data = fetch_json(host, api, Request::post(url)).await?;
    let (graphs, skipped) = (strings(&data["graphs"])?, strings(&data["skipped"])?);
    let enabled = action == "enable";
    let name = js::string(&data["bundle"]);
    let mut lines = vec![format!("Bundle '{name}' {action}d.")];
    if !graphs.is_empty() {
        let verb = if enabled { "Registered" } else { "Removed" };
        lines.push(format!("  {verb}: {}", graphs.join(", ")));
    }
    if !skipped.is_empty() {
        let state = if enabled { "active" } else { "absent" };
        lines.push(format!(
            "  Skipped (already {state}): {}",
            skipped.join(", ")
        ));
    }
    if enabled && name == "plugins" {
        lines.push(String::new());
        lines.push("Tip: switch to the new orchestrator with `/agent vulnresearch`.".into());
    }
    Ok(lines.join("\n"))
}
