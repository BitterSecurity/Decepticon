use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::blue::{blue_body, blue_get};
use super::client::QuantumClient;
use super::config::ServerConfig;
use super::conversation::{build_engagement_state, build_transcript};
use super::findings::{engagement_findings, findings_available};
use super::roe::{materialize_blue_config, provision_engagement};
use super::workspace::{is_workspace_of, selected_engagement, valid_label};

const TOOL_NAMES: [&str; 21] = [
    "decepticon_list_graphs",
    "decepticon_start_engagement",
    "decepticon_engagement_status",
    "decepticon_engagement_findings",
    "decepticon_cancel_engagement",
    "decepticon_list_engagements",
    "decepticon_send_message",
    "decepticon_transcript",
    "decepticon_engagement_state",
    "decepticon_watch",
    "decepticon_plugin_bundles",
    "decepticon_plugin_enable",
    "decepticon_plugin_disable",
    "decepticon_blue_status",
    "decepticon_blue_sources",
    "decepticon_blue_events",
    "decepticon_blue_incidents",
    "decepticon_blue_notifications",
    "decepticon_blue_body",
    "decepticon_blue_search",
    "decepticon_blue_timeline",
];

pub(crate) struct McpServer {
    config: ServerConfig,
    client: QuantumClient,
    runtime_root: PathBuf,
}

impl McpServer {
    pub(crate) fn new(config: ServerConfig) -> Result<Self, super::McpError> {
        Ok(Self {
            client: QuantumClient::new(&config)?,
            config,
            runtime_root: PathBuf::from("/workspace"),
        })
    }

    pub(crate) fn list_tools(&self) -> Value {
        json!({ "tools": TOOL_NAMES.iter().map(|name| tool_def(name)).collect::<Vec<_>>() })
    }

    pub(crate) async fn call_tool(&self, name: &str, arguments: &Value) -> Result<Value, String> {
        match name {
            "decepticon_list_graphs" => self.list_graphs().await,
            "decepticon_start_engagement" => self.start_engagement(arguments).await,
            "decepticon_engagement_status" => self.engagement_status(arguments).await,
            "decepticon_engagement_findings" => self.engagement_findings(arguments),
            "decepticon_cancel_engagement" => self.cancel_engagement(arguments).await,
            "decepticon_list_engagements" => self.list_engagements(arguments).await,
            "decepticon_send_message" => self.send_message(arguments).await,
            "decepticon_transcript" => self.transcript(arguments).await,
            "decepticon_engagement_state" => self.engagement_state(arguments).await,
            "decepticon_watch" => self.watch(arguments).await,
            "decepticon_plugin_bundles" => self.plugin_bundles().await,
            "decepticon_plugin_enable" => self.plugin_toggle(arguments, true).await,
            "decepticon_plugin_disable" => self.plugin_toggle(arguments, false).await,
            "decepticon_blue_status" => self.blue_status().await,
            "decepticon_blue_sources" => {
                blue_get(
                    &self.client,
                    "/sources",
                    false,
                    &[("limit", limit_arg(arguments, 20)?.to_string())],
                )
                .await
            }
            "decepticon_blue_events" => {
                let after = arguments.get("after").and_then(Value::as_i64).unwrap_or(0);
                if after < 0 {
                    return Err("after must be nonnegative".into());
                }
                blue_get(
                    &self.client,
                    "/events",
                    false,
                    &[
                        ("after", after.to_string()),
                        ("limit", limit_arg(arguments, 20)?.to_string()),
                    ],
                )
                .await
            }
            "decepticon_blue_incidents" => {
                blue_get(
                    &self.client,
                    "/incidents",
                    true,
                    &[("limit", limit_arg(arguments, 20)?.to_string())],
                )
                .await
            }
            "decepticon_blue_notifications" => {
                let after = arguments.get("after").and_then(Value::as_i64).unwrap_or(0);
                if after < 0 {
                    return Err("after must be nonnegative".into());
                }
                blue_get(
                    &self.client,
                    "/notifications",
                    true,
                    &[
                        ("after", after.to_string()),
                        ("limit", limit_arg(arguments, 20)?.to_string()),
                    ],
                )
                .await
            }
            "decepticon_blue_body" => self.blue_body(arguments).await,
            "decepticon_blue_search" => self.blue_search(arguments).await,
            "decepticon_blue_timeline" => self.blue_timeline(arguments).await,
            other => Err(format!("unknown tool {other}")),
        }
    }

    async fn list_graphs(&self) -> Result<Value, String> {
        let graphs = self.client.list_graphs().await?;
        Ok(json!(
            graphs
                .into_iter()
                .map(|graph| json!({
                    "assistant_id": graph.assistant_id,
                    "graph_id": graph.graph_id,
                    "name": graph.name,
                }))
                .collect::<Vec<_>>()
        ))
    }

    async fn start_engagement(&self, arguments: &Value) -> Result<Value, String> {
        let targets = string_list(arguments, "targets")?;
        if targets.is_empty() {
            return Err("targets is required".into());
        }
        let instruction = arguments
            .get("instruction")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let scan_mode = arguments
            .get("scan_mode")
            .and_then(Value::as_str)
            .unwrap_or("standard");
        if !matches!(scan_mode, "quick" | "standard" | "deep") {
            return Err("scan_mode must be quick, standard, or deep".into());
        }
        let name = arguments
            .get("engagement_name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(default_engagement_name);
        if !valid_label(&name) {
            return Err(format!(
                "invalid engagement_name {name:?}; must match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}} (no path separators or '..')"
            ));
        }
        let out_of_scope = optional_string_list(arguments, "out_of_scope")?;
        let workspace_path = provision_engagement(&name, &targets, &out_of_scope, &self.runtime_root)
            .await
            .map_err(|error| match error {
                super::roe::ProvisionError::Binding(message) => message,
                super::roe::ProvisionError::Scope(message) => format!(
                    "cannot start engagement {name:?}: {message}. Provide at least one in-scope target; engagements run only against an authorized scope."
                ),
            })?;
        if let Some(blue_target) = arguments.get("blue_target").and_then(Value::as_str) {
            materialize_blue_config(blue_target).map_err(|error| {
                format!("cannot materialize blue configuration for {name:?}: {error}")
            })?;
        }
        let assistant = arguments
            .get("assistant")
            .and_then(Value::as_str)
            .unwrap_or(&self.config.default_assistant);
        if !is_workspace_of_root(&name, &workspace_path, &self.runtime_root) {
            return Err(format!(
                "workspace_path {workspace_path:?} is not bound to engagement {name:?}"
            ));
        }
        let workflow_id = arguments.get("workflow_id").and_then(Value::as_str);
        let workflow_version = arguments.get("workflow_version").and_then(Value::as_str);
        let mut configurable = json!({
            "engagement_name": name,
            "workspace_path": workspace_path,
            "scan_mode": scan_mode,
        });
        match role_purpose(assistant) {
            "planning" => {
                if let Some(id) = nonempty_env("DECEPTICON_PLANNING_WORKFLOW_ID") {
                    configurable["planning_workflow_id"] = json!(id);
                }
                if let Some(version) = nonempty_env("DECEPTICON_PLANNING_WORKFLOW_VERSION") {
                    if configurable.get("planning_workflow_id").is_none() {
                        return Err(
                            "planning_workflow_version requires planning_workflow_id".into()
                        );
                    }
                    configurable["planning_workflow_version"] = json!(version);
                }
            }
            "execution" => {
                apply_workflow(&mut configurable, workflow_id, workflow_version, "")?;
            }
            _ => {}
        }
        let scope_payload = json!({
            "targets": targets,
            "scope_mode": "full",
            "diff_files": [],
            "scan_mode": scan_mode,
            "instruction": instruction,
        });
        let thread = self
            .client
            .create_thread(json!({
                "engagement_name": name,
                "workspace_path": workspace_path,
                "assistantId": assistant,
            }))
            .await?;
        let thread_id = thread
            .get("thread_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "thread create returned no thread_id".to_string())?
            .to_owned();
        let run = self
            .client
            .create_run(
                &thread_id,
                json!({
                    "assistant_id": assistant,
                    "input": {
                        "messages": [{
                            "role": "user",
                            "content": format!(
                                "Run an authorized security engagement. Scope and rules of engagement are attached as JSON:\n\n{}",
                                serde_json::to_string_pretty(&scope_payload).unwrap_or_default()
                            )
                        }],
                        "engagement_name": name,
                        "workspace_path": workspace_path,
                        "scan_scope": scope_payload,
                    },
                    "config": { "configurable": configurable },
                }),
            )
            .await?;
        Ok(json!({
            "engagement_name": name,
            "thread_id": thread_id,
            "run_id": run.get("run_id").and_then(Value::as_str).unwrap_or(""),
            "assistant": assistant,
            "status": run.get("status").and_then(Value::as_str).unwrap_or("pending"),
            "langgraph_url": self.client.base_url(),
            "workspace_path": workspace_path,
        }))
    }

    async fn engagement_status(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        if !selected_engagement().is_empty() {
            selected_thread_state(&self.client, thread_id).await?;
        }
        let latest = self.client.latest_run(thread_id).await?;
        let engagement_name = arguments
            .get("engagement_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        Ok(json!({
            "thread_id": thread_id,
            "run_id": latest.as_ref().and_then(|run| run.get("run_id")).and_then(Value::as_str),
            "status": latest.as_ref().and_then(|run| run.get("status")).and_then(Value::as_str).unwrap_or("none"),
            "findings_available": !engagement_name.is_empty() && findings_available(engagement_name, &self.runtime_root),
        }))
    }

    fn engagement_findings(&self, arguments: &Value) -> Result<Value, String> {
        let engagement_name = required_str(arguments, "engagement_name")?;
        let include_sarif = arguments
            .get("include_sarif")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        engagement_findings(engagement_name, include_sarif, &self.runtime_root)
    }

    async fn cancel_engagement(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        if !selected_engagement().is_empty() {
            selected_thread_state(&self.client, thread_id).await?;
        }
        let latest = self.client.latest_run(thread_id).await?;
        let Some(run) = latest else {
            return Ok(json!("no active run to cancel"));
        };
        let status = run.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "pending" && status != "running" {
            return Ok(json!("no active run to cancel"));
        }
        let run_id = run
            .get("run_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "active run has no run_id".to_string())?;
        self.client.cancel_run(thread_id, run_id).await?;
        Ok(json!(format!("cancelled {run_id}")))
    }

    async fn list_engagements(&self, arguments: &Value) -> Result<Value, String> {
        let limit = clamp(
            arguments.get("limit").and_then(Value::as_i64).unwrap_or(20),
            1,
            100,
        ) as usize;
        let selected = selected_engagement();
        let fetch = if selected.is_empty() { limit } else { 100 };
        let threads = self.client.list_threads(fetch).await?;
        let mut rows = Vec::new();
        for thread in threads {
            let values = thread.get("values").cloned().unwrap_or(json!({}));
            let name = values.get("engagement_name").and_then(Value::as_str);
            if !selected.is_empty() && name != Some(selected.as_str()) {
                continue;
            }
            let thread_id = thread
                .get("thread_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !selected.is_empty()
                && selected_thread_state(&self.client, thread_id)
                    .await
                    .is_err()
            {
                continue;
            }
            rows.push(json!({
                "thread_id": thread_id,
                "engagement_name": name,
                "status": thread.get("status").and_then(Value::as_str).unwrap_or("unknown"),
                "created_at": thread.get("created_at").and_then(Value::as_str),
                "updated_at": thread.get("updated_at").and_then(Value::as_str),
            }));
            if rows.len() == limit {
                break;
            }
        }
        Ok(json!(rows))
    }

    async fn send_message(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        let message = required_str(arguments, "message")?;
        if !selected_engagement().is_empty() {
            selected_thread_state(&self.client, thread_id).await?;
        }
        let assistant = if let Some(assistant) = arguments.get("assistant").and_then(Value::as_str)
        {
            assistant.to_owned()
        } else if let Some(run) = self.client.latest_run(thread_id).await? {
            run.get("assistant_id")
                .and_then(Value::as_str)
                .unwrap_or(&self.config.default_assistant)
                .to_owned()
        } else {
            self.config.default_assistant.clone()
        };
        let (override_model, body) = split_model_command(message);
        let mut payload = json!({
            "assistant_id": assistant,
            "multitask_strategy": "enqueue",
        });
        if let Some(model) = override_model {
            payload["input"] = if body.is_empty() {
                json!({ "messages": [] })
            } else {
                json!({ "messages": [{ "role": "user", "content": body }] })
            };
            payload["config"] = json!({ "configurable": { "model_override": model } });
        } else {
            payload["input"] = json!({ "messages": [{ "role": "user", "content": message }] });
        }
        let run = self.client.create_run(thread_id, payload).await?;
        Ok(json!({
            "thread_id": thread_id,
            "run_id": run.get("run_id").and_then(Value::as_str).unwrap_or(""),
            "assistant": assistant,
            "status": run.get("status").and_then(Value::as_str).unwrap_or("pending"),
        }))
    }

    async fn transcript(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        let state = selected_thread_state(&self.client, thread_id).await?;
        let status = run_status(&self.client, thread_id).await?;
        let after = arguments
            .get("after_index")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let limit = clamp(
            arguments.get("limit").and_then(Value::as_i64).unwrap_or(40),
            1,
            200,
        ) as usize;
        Ok(build_transcript(&state, thread_id, &status, after, limit))
    }

    async fn engagement_state(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        let state = selected_thread_state(&self.client, thread_id).await?;
        let status = run_status(&self.client, thread_id).await?;
        Ok(build_engagement_state(&state, thread_id, &status))
    }

    async fn watch(&self, arguments: &Value) -> Result<Value, String> {
        let thread_id = required_str(arguments, "thread_id")?;
        if !selected_engagement().is_empty() {
            selected_thread_state(&self.client, thread_id).await?;
        }
        let latest = self.client.latest_run(thread_id).await?;
        let run_id = latest
            .as_ref()
            .and_then(|run| run.get("run_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let status = latest
            .as_ref()
            .and_then(|run| run.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned();
        if run_id.is_none() || (status != "pending" && status != "running") {
            return Ok(json!({
                "thread_id": thread_id,
                "run_id": run_id,
                "run_status": status,
                "events": [],
                "truncated": false,
            }));
        }
        let max_seconds = clamp(
            arguments
                .get("max_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(20),
            1,
            45,
        ) as f64;
        let max_events = clamp(
            arguments
                .get("max_events")
                .and_then(Value::as_i64)
                .unwrap_or(40),
            1,
            100,
        ) as usize;
        let (events, truncated) = self
            .client
            .watch_run(
                thread_id,
                run_id.as_deref().unwrap(),
                max_seconds,
                max_events,
            )
            .await?;
        Ok(json!({
            "thread_id": thread_id,
            "run_id": run_id,
            "run_status": status,
            "events": events,
            "truncated": truncated,
        }))
    }

    async fn plugin_bundles(&self) -> Result<Value, String> {
        let url = format!("{}/_decepticon/bundles", self.client.base_url());
        let payload = self.client.request_json(reqwest::Method::GET, &url).await?;
        if payload.is_object() {
            Ok(payload)
        } else {
            Err("plugin bundle API returned a non-object response".into())
        }
    }

    async fn plugin_toggle(&self, arguments: &Value, enable: bool) -> Result<Value, String> {
        let name = bundle_name(required_str(arguments, "name")?)?;
        if !enable && name == "standard" {
            return Err("the standard bundle cannot be disabled".into());
        }
        let inventory = self.plugin_bundles().await?;
        if inventory.get("toggle_supported") == Some(&Value::Bool(false)) {
            return Err(
                "Bundle changes are unavailable in this Rust runtime. Plugin graphs and runtime activation are not implemented yet."
                    .into(),
            );
        }
        let action = if enable { "enable" } else { "disable" };
        let url = format!(
            "{}/_decepticon/bundles/{name}/{action}",
            self.client.base_url()
        );
        self.client.request_json(reqwest::Method::POST, &url).await
    }

    async fn blue_status(&self) -> Result<Value, String> {
        let sensor = blue_get(&self.client, "/metrics", false, &[]).await?;
        let monitor = blue_get(&self.client, "/metrics", true, &[]).await?;
        Ok(json!({ "sensor": sensor, "monitor": monitor }))
    }

    async fn blue_body(&self, arguments: &Value) -> Result<Value, String> {
        let reference = required_str(arguments, "ref")?;
        if reference.len() != 32
            || !reference
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("ref must be a 32-character lowercase hex body reference".into());
        }
        let max_bytes = arguments
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(65536) as usize;
        if !(1..=262144).contains(&max_bytes) {
            return Err("max_bytes must be between 1 and 262144".into());
        }
        blue_body(&self.client, reference, max_bytes).await
    }

    async fn blue_search(&self, arguments: &Value) -> Result<Value, String> {
        let field = required_str(arguments, "field")?;
        let value = required_str(arguments, "value")?;
        if !matches!(field, "request_id" | "trace_id" | "source")
            || value.is_empty()
            || value.len() > 256
        {
            return Err("field must be request_id, trace_id, or source; value 1-256 chars".into());
        }
        let mut query = vec![
            ("field", field.to_owned()),
            ("value", value.to_owned()),
            ("limit", limit_arg(arguments, 20)?.to_string()),
        ];
        if let Some(before) = arguments.get("before").and_then(Value::as_i64) {
            if before < 1 {
                return Err("before must be a positive sequence".into());
            }
            query.push(("before", before.to_string()));
        }
        let refs: Vec<(&str, String)> = query.iter().map(|(k, v)| (*k, v.clone())).collect();
        blue_get(&self.client, "/search", false, &refs).await
    }

    async fn blue_timeline(&self, arguments: &Value) -> Result<Value, String> {
        let start_at = required_str(arguments, "start_at")?;
        let end_at = required_str(arguments, "end_at")?;
        let start = chrono::DateTime::parse_from_rfc3339(&start_at.replace('Z', "+00:00"))
            .map_err(|_| "start_at and end_at need timezones and a window <= 1 hour".to_string())?;
        let end = chrono::DateTime::parse_from_rfc3339(&end_at.replace('Z', "+00:00"))
            .map_err(|_| "start_at and end_at need timezones and a window <= 1 hour".to_string())?;
        let seconds = (end - start).num_seconds();
        if seconds <= 0 || seconds > 3600 {
            return Err("start_at and end_at need timezones and a window <= 1 hour".into());
        }
        let mut query = vec![
            ("start_at", start_at.to_owned()),
            ("end_at", end_at.to_owned()),
            ("limit", limit_arg(arguments, 50)?.to_string()),
        ];
        if let Some(source) = arguments.get("source").and_then(Value::as_str) {
            if source.is_empty() || source.len() > 256 {
                return Err("source must be 1-256 characters".into());
            }
            query.push(("source", source.to_owned()));
        }
        if let Some(before) = arguments.get("before").and_then(Value::as_i64) {
            if before < 1 {
                return Err("before must be a positive sequence".into());
            }
            query.push(("before", before.to_string()));
        }
        let refs: Vec<(&str, String)> = query.iter().map(|(k, v)| (*k, v.clone())).collect();
        blue_get(&self.client, "/timeline", false, &refs).await
    }
}

async fn selected_thread_state(client: &QuantumClient, thread_id: &str) -> Result<Value, String> {
    let state = client.get_state(thread_id).await?;
    if !state.is_object() {
        return Err("invalid engagement thread state".into());
    }
    let selected = selected_engagement();
    if selected.is_empty() {
        return Ok(state);
    }
    let values = state.get("values").cloned().unwrap_or(Value::Null);
    let name = values
        .get("engagement_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let workspace = values
        .get("workspace_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    if name != selected || !is_workspace_of(&selected, workspace) {
        return Err("thread does not belong to the selected engagement workspace".into());
    }
    Ok(state)
}

async fn run_status(client: &QuantumClient, thread_id: &str) -> Result<String, String> {
    Ok(client
        .latest_run(thread_id)
        .await?
        .and_then(|run| run.get("status").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "none".into()))
}

fn tool_def(name: &str) -> Value {
    json!({
        "name": name,
        "description": tool_description(name),
        "inputSchema": tool_schema(name),
    })
}

fn tool_description(name: &str) -> &'static str {
    match name {
        "decepticon_list_graphs" => {
            "List the engagement graphs the connected Decepticon server exposes."
        }
        "decepticon_start_engagement" => {
            "Start an authorized Decepticon engagement against one or more targets."
        }
        "decepticon_engagement_status" => {
            "Report an engagement's latest run status and whether findings exist yet."
        }
        "decepticon_engagement_findings" => {
            "Fetch the findings summary for an engagement, optionally with full SARIF."
        }
        "decepticon_cancel_engagement" => "Cancel the active run on an engagement thread.",
        "decepticon_list_engagements" => {
            "List recent engagements, most recent first, to browse or resume."
        }
        "decepticon_send_message" => {
            "Send an operator message into a running or standing engagement."
        }
        "decepticon_transcript" => "Read the engagement transcript from after_index onward.",
        "decepticon_engagement_state" => {
            "Inspect engagement context: OPPLAN, objectives, scope, and phase."
        }
        "decepticon_watch" => "Tail the live run stream for a few seconds.",
        "decepticon_plugin_bundles" => {
            "List available agent plugin bundles and their live enabled state."
        }
        "decepticon_plugin_enable" => {
            "Enable a named agent plugin bundle for this running server session."
        }
        "decepticon_plugin_disable" => {
            "Disable a named optional agent plugin bundle for this server session."
        }
        "decepticon_blue_status" => {
            "Read live sensor and monitor metrics, including collection and watch state."
        }
        "decepticon_blue_sources" => {
            "List target log and ingress sources that actually delivered events."
        }
        "decepticon_blue_events" => "Read target events after an exact receiver sequence.",
        "decepticon_blue_incidents" => "Read incidents produced by the standing Blue Cell monitor.",
        "decepticon_blue_notifications" => "Read defensive messages after a notification sequence.",
        "decepticon_blue_body" => {
            "Read a bounded preview of a captured HTTP request body by reference."
        }
        "decepticon_blue_search" => {
            "Find target evidence by exact request_id, trace_id, or source."
        }
        "decepticon_blue_timeline" => "Read target events in a one-hour receiver-time window.",
        _ => "Decepticon MCP tool.",
    }
}

fn tool_schema(name: &str) -> Value {
    match name {
        "decepticon_start_engagement" => json!({
            "type": "object",
            "properties": {
                "targets": { "type": "array", "items": { "type": "string" } },
                "instruction": { "type": "string" },
                "scan_mode": { "type": "string" },
                "engagement_name": { "type": "string" },
                "assistant": { "type": "string" },
                "out_of_scope": { "type": "array", "items": { "type": "string" } },
                "workflow_id": { "type": "string" },
                "workflow_version": { "type": "string" },
                "blue_target": { "type": "string" },
                "blue_logs": { "type": "string" }
            },
            "required": ["targets"]
        }),
        "decepticon_engagement_status" => json!({
            "type": "object",
            "properties": { "thread_id": { "type": "string" }, "engagement_name": { "type": "string" } },
            "required": ["thread_id"]
        }),
        "decepticon_engagement_findings" => json!({
            "type": "object",
            "properties": { "engagement_name": { "type": "string" }, "include_sarif": { "type": "boolean" } },
            "required": ["engagement_name"]
        }),
        "decepticon_cancel_engagement" | "decepticon_engagement_state" => json!({
            "type": "object",
            "properties": { "thread_id": { "type": "string" } },
            "required": ["thread_id"]
        }),
        "decepticon_transcript" => json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "after_index": { "type": "integer" },
                "limit": { "type": "integer" }
            },
            "required": ["thread_id"]
        }),
        "decepticon_watch" => json!({
            "type": "object",
            "properties": {
                "thread_id": { "type": "string" },
                "max_seconds": { "type": "integer" },
                "max_events": { "type": "integer" }
            },
            "required": ["thread_id"]
        }),
        "decepticon_send_message" => json!({
            "type": "object",
            "properties": { "thread_id": { "type": "string" }, "message": { "type": "string" }, "assistant": { "type": "string" } },
            "required": ["thread_id", "message"]
        }),
        "decepticon_list_engagements" => json!({
            "type": "object",
            "properties": { "limit": { "type": "integer" } }
        }),
        "decepticon_plugin_enable" | "decepticon_plugin_disable" => json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"]
        }),
        "decepticon_blue_sources" | "decepticon_blue_incidents" => json!({
            "type": "object",
            "properties": { "limit": { "type": "integer" } }
        }),
        "decepticon_blue_events" | "decepticon_blue_notifications" => json!({
            "type": "object",
            "properties": { "after": { "type": "integer" }, "limit": { "type": "integer" } }
        }),
        "decepticon_blue_body" => json!({
            "type": "object",
            "properties": { "ref": { "type": "string" }, "max_bytes": { "type": "integer" } },
            "required": ["ref"]
        }),
        "decepticon_blue_search" => json!({
            "type": "object",
            "properties": {
                "field": { "type": "string" },
                "value": { "type": "string" },
                "limit": { "type": "integer" },
                "before": { "type": "integer" }
            },
            "required": ["field", "value"]
        }),
        "decepticon_blue_timeline" => json!({
            "type": "object",
            "properties": {
                "start_at": { "type": "string" },
                "end_at": { "type": "string" },
                "source": { "type": "string" },
                "limit": { "type": "integer" },
                "before": { "type": "integer" }
            },
            "required": ["start_at", "end_at"]
        }),
        _ => json!({ "type": "object", "properties": {} }),
    }
}

fn required_str<'a>(arguments: &'a Value, key: &str) -> Result<&'a str, String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

fn string_list(arguments: &Value, key: &str) -> Result<Vec<String>, String> {
    arguments
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| format!("{key} is required"))
}

fn optional_string_list(arguments: &Value, key: &str) -> Result<Vec<String>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()),
        Some(_) => Err(format!("{key} must be an array of strings")),
    }
}

fn limit_arg(arguments: &Value, default: i64) -> Result<i64, String> {
    let value = arguments
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(default);
    if (1..=100).contains(&value) {
        Ok(value)
    } else {
        Err("limit must be between 1 and 100".into())
    }
}

fn bundle_name(name: &str) -> Result<&str, String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        });
    if valid {
        Ok(name)
    } else {
        Err("bundle name must be 1-64 lowercase letters, digits, _ or -".into())
    }
}

fn default_engagement_name() -> String {
    format!("mcp-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"))
}

fn role_purpose(assistant: &str) -> &'static str {
    match assistant {
        "soundwave" => "planning",
        "blue_cell" | "autobot" => "observation",
        _ => "execution",
    }
}

fn apply_workflow(
    configurable: &mut Value,
    workflow_id: Option<&str>,
    workflow_version: Option<&str>,
    prefix: &str,
) -> Result<(), String> {
    if workflow_version.is_some() && workflow_id.is_none() {
        return Err(format!(
            "{prefix}workflow_version requires {prefix}workflow_id"
        ));
    }
    if let Some(id) = workflow_id {
        if !valid_workflow_id(id) {
            return Err(format!("invalid {prefix}workflow_id"));
        }
        configurable[format!("{prefix}workflow_id")] = json!(id);
    }
    if let Some(version) = workflow_version {
        if !valid_workflow_version(version) {
            return Err(format!("invalid {prefix}workflow_version"));
        }
        configurable[format!("{prefix}workflow_version")] = json!(version);
    }
    Ok(())
}

fn valid_workflow_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn valid_workflow_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
}

fn split_model_command(message: &str) -> (Option<String>, String) {
    let trimmed = message.trim_start();
    let mut parts = trimmed.splitn(3, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let rest = parts.next().unwrap_or("");
    if first.eq_ignore_ascii_case("/model")
        && let Some(model) = second.filter(|value| !value.is_empty())
    {
        (Some(model.to_owned()), rest.to_owned())
    } else {
        (None, message.to_owned())
    }
}

fn clamp(value: i64, low: i64, high: i64) -> i64 {
    value.max(low).min(high)
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn is_workspace_of_root(engagement_name: &str, workspace_path: &str, runtime_root: &Path) -> bool {
    let root = runtime_root.display().to_string();
    workspace_path == root || workspace_path == format!("{root}/{engagement_name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_lists_twenty_one_tools() {
        assert_eq!(TOOL_NAMES.len(), 21);
    }
}
