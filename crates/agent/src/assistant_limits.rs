//! Seed compiled graph limits where the default assistant permits updates.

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

/// After the listener starts, seed editable defaults and retry failed requests.
/// Active defaults reject config edits; their run limits remain unchanged.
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
    seed_once_at(&client, &base, limits).await
}

async fn seed_once_at(
    client: &reqwest::Client,
    base: &str,
    limits: &BTreeMap<String, usize>,
) -> Result<(), String> {
    for (graph_id, limit) in limits {
        apply_limit(client, base, graph_id, *limit).await?;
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
    // The active system default assistant only accepts description edits,
    // so this config PATCH is permanently rejected. Work graph dispatch sets
    // its per-invocation limit in quantum_invocation. Other run paths still
    // use a stored assistant limit if present, or the process default.
    if response.status() == reqwest::StatusCode::CONFLICT {
        let expected =
            format!("active default assistant {assistant_id} only accepts description updates");
        let detail = response
            .json::<Value>()
            .await
            .map_err(|error| format!("{graph_id} conflict body: {error}"))?;
        if detail.get("detail").and_then(Value::as_str) == Some(expected.as_str()) {
            return Ok(());
        }
        return Err(format!("{graph_id} patch status 409: unexpected conflict"));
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{Json, Router, extract::Path, http::StatusCode, routing::get};
    use quantum_agent_api::state::default_assistant_id;

    use super::{apply_limit, seed_once_at};

    async fn mock_assistant(
        patch_status: StatusCode,
        expected_conflict: bool,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let patches = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&patches);
        let router = Router::new().route(
            "/assistants/{id}",
            get(|| async {
                Json(serde_json::json!({"metadata": {"created_by": "system"}, "config": {}}))
            })
            .patch(move |Path(id): Path<String>| {
                let observed = Arc::clone(&observed);
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    let detail = if expected_conflict {
                        format!("active default assistant {id} only accepts description updates")
                    } else {
                        "other conflict or temporary failure".to_owned()
                    };
                    (patch_status, Json(serde_json::json!({"detail": detail})))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("listener address")
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("mock server");
        });
        (base, patches, server)
    }

    #[tokio::test]
    async fn active_default_assistant_conflict_does_not_retry() {
        let (base, patches, server) = mock_assistant(StatusCode::CONFLICT, true).await;
        let client = reqwest::Client::new();
        assert!(apply_limit(&client, &base, "ad_operator", 80).await.is_ok());
        assert_eq!(patches.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn other_patch_failures_remain_errors() {
        let (base, patches, server) = mock_assistant(StatusCode::SERVICE_UNAVAILABLE, false).await;
        let client = reqwest::Client::new();
        assert!(
            apply_limit(&client, &base, "ad_operator", 80)
                .await
                .is_err()
        );
        assert_eq!(patches.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn unrelated_conflict_remains_an_error() {
        let (base, patches, server) = mock_assistant(StatusCode::CONFLICT, false).await;
        let client = reqwest::Client::new();
        assert!(
            apply_limit(&client, &base, "ad_operator", 80)
                .await
                .is_err()
        );
        assert_eq!(patches.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn conflict_does_not_block_later_graphs() {
        let first_id = default_assistant_id("a_conflict");
        let second_id = default_assistant_id("z_success");
        let patches = Arc::new(AtomicUsize::new(0));
        let second_reads = Arc::new(AtomicUsize::new(0));
        let router = Router::new().route(
            "/assistants/{id}",
            get({
                let second_id = second_id.clone();
                let second_reads = Arc::clone(&second_reads);
                move |Path(id): Path<String>| {
                    let second_id = second_id.clone();
                    let second_reads = Arc::clone(&second_reads);
                    async move {
                        if id == second_id {
                            second_reads.fetch_add(1, Ordering::SeqCst);
                            Json(serde_json::json!({"metadata": {"created_by": "system"}, "config": {"recursion_limit": 120}}))
                        } else {
                            Json(serde_json::json!({"metadata": {"created_by": "system"}, "config": {}}))
                        }
                    }
                }
            })
            .patch({
                let patches = Arc::clone(&patches);
                move |Path(id): Path<String>| {
                    let patches = Arc::clone(&patches);
                    let first_id = first_id.clone();
                    async move {
                        patches.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(id, first_id);
                        (
                            StatusCode::CONFLICT,
                            Json(serde_json::json!({"detail": format!("active default assistant {id} only accepts description updates")})),
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("listener address")
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("mock server");
        });
        let limits = BTreeMap::from([("a_conflict".into(), 80), ("z_success".into(), 120)]);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                seed_once_at(&reqwest::Client::new(), &base, &limits)
            )
            .await
            .expect("seed completes")
            .is_ok()
        );
        assert_eq!(patches.load(Ordering::SeqCst), 1);
        assert_eq!(second_reads.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
