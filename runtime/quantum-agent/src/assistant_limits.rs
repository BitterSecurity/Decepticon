//! Write each compiled graph's recursion limit onto its system default assistant.

use std::collections::BTreeMap;
use std::time::Duration;

use quantum_agent_api::registry::GraphRegistry;
use quantum_agent_api::state::default_assistant_id;
use serde_json::{Map, Value, json};

use crate::dc_v1;
use crate::step_budget::{compiled_step_budget, effective_recursion_limit, hook_node_counts};

/// Graph-sized limits for registered graphs that compiled with a step budget.
pub fn graph_limits(graphs: &GraphRegistry, coordinator: usize) -> BTreeMap<String, usize> {
    let mut limits = BTreeMap::new();
    for graph_id in graphs.ids() {
        let Some(budget) = compiled_step_budget(&graph_id, coordinator) else {
            continue;
        };
        let Some(registered) = graphs.get(&graph_id) else {
            continue;
        };
        let hooks = hook_node_counts(registered.graph.nodes.keys().map(String::as_str));
        limits.insert(graph_id, effective_recursion_limit(budget, Some(hooks)));
    }
    limits
}

/// After the listener accepts assistant updates, write `limits` and retry until GET matches.
pub fn spawn_seed(limits: BTreeMap<String, usize>) {
    if limits.is_empty() {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        eprintln!("assistant recursion_limit seed needs a Tokio runtime");
        return;
    };
    handle.spawn(async move {
        loop {
            match seed_once(&limits).await {
                Ok(()) => return,
                Err(error) => {
                    eprintln!("assistant recursion_limit seed retry: {error}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    });
}

async fn seed_once(limits: &BTreeMap<String, usize>) -> Result<(), String> {
    let base = dc_v1::loopback_base();
    let client = crate::api_auth::with_client_token(reqwest::Client::builder())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| error.to_string())?;
    wait_until_ready(&client, &base).await?;
    for (graph_id, limit) in limits {
        apply_limit(&client, &base, graph_id, *limit).await?;
    }
    Ok(())
}

async fn wait_until_ready(client: &reqwest::Client, base: &str) -> Result<(), String> {
    for _ in 0..150 {
        if client
            .get(format!("{base}/ok"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err("listener did not become ready".into())
}

async fn apply_limit(
    client: &reqwest::Client,
    base: &str,
    graph_id: &str,
    limit: usize,
) -> Result<(), String> {
    let assistant_id = default_assistant_id(graph_id);
    let assistant = get_assistant(client, base, &assistant_id).await?;
    if assistant
        .pointer("/metadata/created_by")
        .and_then(Value::as_str)
        != Some("system")
    {
        return Ok(());
    }
    if assistant
        .pointer("/config/recursion_limit")
        .and_then(Value::as_u64)
        == Some(limit as u64)
    {
        return Ok(());
    }
    let mut config = match assistant.get("config") {
        Some(Value::Object(config)) => config.clone(),
        _ => Map::new(),
    };
    config.insert("recursion_limit".into(), json!(limit));
    let response = client
        .patch(format!("{base}/assistants/{assistant_id}"))
        .json(&json!({ "config": config }))
        .send()
        .await
        .map_err(|error| format!("{graph_id} patch: {error}"))?;
    // Active default (system) assistants reject config writes: the platform only
    // allows description updates and returns 409. The per-run recursion limit is
    // still applied at invocation (see quantum_invocation), so treat a 409 as a
    // permanent skip instead of retrying forever. Without this, the seed loop
    // retried the rejected PATCH ~5x/second indefinitely and pinned the
    // orchestrator (regression from #1914).
    if response.status() == reqwest::StatusCode::CONFLICT {
        return Ok(());
    }
    if !response.status().is_success() {
        return Err(format!(
            "{graph_id} patch status {}",
            response.status().as_u16()
        ));
    }
    let stored = get_assistant(client, base, &assistant_id).await?;
    if stored
        .pointer("/config/recursion_limit")
        .and_then(Value::as_u64)
        != Some(limit as u64)
    {
        return Err(format!("{graph_id} stored recursion_limit did not match"));
    }
    Ok(())
}

async fn get_assistant(
    client: &reqwest::Client,
    base: &str,
    assistant_id: &str,
) -> Result<Value, String> {
    let response = client
        .get(format!("{base}/assistants/{assistant_id}"))
        .send()
        .await
        .map_err(|error| format!("assistant {assistant_id}: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "assistant {assistant_id} status {}",
            response.status().as_u16()
        ));
    }
    response
        .json()
        .await
        .map_err(|error| format!("assistant {assistant_id} body: {error}"))
}
