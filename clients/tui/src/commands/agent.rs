//! `/agent`: list or switch the orchestrator for this process.

use std::time::Duration;

use indexmap::IndexSet;
use serde_json::json;

use super::types::{Command, CommandContext};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::js;
use crate::signal::AbortSignal;

const PAGE_SIZE: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(10);

pub const AGENT: Command = Command {
    name: "agent",
    description: "Show or switch the active orchestrator for this session",
    aliases: &[],
    argument_hint: Some("[<name> | clear]"),
    is_hidden: false,
    complete: None,
    execute: |args, context| {
        Box::pin(async move {
            match js::trim(&args) {
                "" => list(&*context).await,
                "clear" | "off" | "none" => clear(&*context).await,
                name => switch(name, &*context).await,
            }
        })
    },
};

/// Graph IDs registered on the server, across all pages and within one deadline.
async fn orchestrators(host: &Host) -> Result<IndexSet<String>> {
    let (api_url, signal) = (host.env.api_url(), AbortSignal::timeout(TIMEOUT));
    let mut graphs = IndexSet::new();
    for page in 0.. {
        let request = Request::post(format!("{api_url}/assistants/search"))
            .json(&json!({ "limit": PAGE_SIZE, "offset": page * PAGE_SIZE }));
        let response = host.fetch_api(request, &api_url, &signal).await?;
        if !response.ok() {
            let status = response.status();
            return Err(Error::new(format!(
                "assistants/search HTTP {status}: {}",
                response.text().await?
            )));
        }
        let page = response.json().await?;
        let rows = page
            .as_array()
            .ok_or_else(|| Error::type_error("assistants is not iterable"))?;
        graphs.extend(rows.iter().map(|row| js::string(&row["graph_id"])));
        if rows.len() < PAGE_SIZE {
            break;
        }
    }
    Ok(graphs)
}

async fn list(context: &dyn CommandContext) {
    let graphs = match orchestrators(context.host()).await {
        Ok(graphs) => graphs,
        Err(error) => {
            context.add_system_event(&format!("Could not list orchestrators: {}", error.message));
            return;
        }
    };
    let current = context.host().assistant_override();
    let mut lines = vec![if current.is_empty() {
        "No override active — using the launcher's default orchestrator selection.".into()
    } else {
        format!("Active orchestrator override: {current}")
    }];
    lines.extend([String::new(), "Available orchestrators:".into()]);
    if graphs.is_empty() {
        lines.push("  (none — is the langgraph stack up?)".into());
    }
    lines.extend(
        graphs
            .iter()
            .map(|graph| format!("  {} {graph}", if *graph == current { "*" } else { " " })),
    );
    lines.extend(
        [
            "",
            "Usage:",
            "  /agent <name>     Switch (e.g. /agent vulnresearch)",
            "  /agent clear      Drop the override, resume default behaviour",
        ]
        .map(String::from),
    );
    context.add_system_event(&lines.join("\n"));
}

async fn clear(context: &dyn CommandContext) {
    let host = context.host();
    let previous = host.assistant_override();
    let initial = host
        .env
        .non_empty("DECEPTICON_ASSISTANT_ID")
        .unwrap_or_else(|| "decepticon".into());
    if !context.select_assistant(&initial).await {
        return;
    }
    host.set_assistant_override("");
    context.add_system_event(&if previous.is_empty() {
        "No override was set.".into()
    } else {
        format!("Orchestrator override cleared (was '{previous}'). Default behaviour resumes on next message.")
    });
}

async fn switch(name: &str, context: &dyn CommandContext) {
    let graphs = match orchestrators(context.host()).await {
        Ok(graphs) => graphs,
        Err(error) => {
            context.add_system_event(&format!("Failed to switch orchestrator: {}", error.message));
            return;
        }
    };
    if !graphs.contains(name) {
        let available = if graphs.is_empty() {
            "No orchestrators registered — is the langgraph stack up?".into()
        } else {
            let names: Vec<&str> = graphs.iter().map(String::as_str).collect();
            format!("Available: {}.", names.join(", "))
        };
        context.add_system_event(&format!(
            "'{name}' isn't currently registered with the agent runtime. {available}"
        ));
        return;
    }
    if !context.select_assistant(name).await {
        return;
    }
    context.host().set_assistant_override(name);
    context.add_system_event(&format!(
        "Active orchestrator: {name}\nNext message routes here. Type /agent clear to revert."
    ));
}
