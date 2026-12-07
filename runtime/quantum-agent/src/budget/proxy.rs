//! LiteLLM pricing and spend reads for capped Quantum model calls.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::future::BoxFuture;
use quantum_agent_harness::prelude::Fail;
use reqwest::{Client, Url, redirect::Policy};
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

use super::{PricingRejection, PricingVerifier, SpendReader};

const INVENTORY_TTL: Duration = Duration::from_secs(60);

struct CachedInventory {
    priced: Arc<HashMap<String, bool>>,
    fetched_at: Instant,
}

pub struct ProxyBudgetClient {
    root: Url,
    key_file: PathBuf,
    http: Client,
    inventory: RwLock<Option<CachedInventory>>,
    refresh: Mutex<()>,
}

impl ProxyBudgetClient {
    pub fn new(model_base_url: &str, key_file: PathBuf) -> Result<Arc<Self>, String> {
        let mut root = Url::parse(model_base_url).map_err(|_| "invalid model proxy URL")?;
        if !matches!(root.scheme(), "http" | "https")
            || root.host_str().is_none()
            || !root.username().is_empty()
            || root.password().is_some()
            || root.query().is_some()
            || root.fragment().is_some()
        {
            return Err(
                "budget requires an HTTP(S) LiteLLM proxy URL without credentials or query".into(),
            );
        }
        let path = root.path().trim_end_matches('/').to_owned();
        match path.as_str() {
            "" | "/v1" => root.set_path("/"),
            _ => return Err("budget requires the LiteLLM proxy root or /v1 model endpoint".into()),
        }
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .build()
            .map_err(|_| "cannot create LiteLLM budget client")?;
        Ok(Arc::new(Self {
            root,
            key_file,
            http,
            inventory: RwLock::new(None),
            refresh: Mutex::new(()),
        }))
    }

    async fn key(&self) -> Result<String, ()> {
        let key = tokio::fs::read_to_string(&self.key_file)
            .await
            .map_err(|_| ())?;
        let key = key.trim();
        if key.is_empty() {
            return Err(());
        }
        Ok(key.to_owned())
    }

    async fn get(&self, path: &str) -> Result<Value, ()> {
        let key = self.key().await?;
        let url = self.root.join(path).map_err(|_| ())?;
        self.http
            .get(url)
            .bearer_auth(key)
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?
            .json::<Value>()
            .await
            .map_err(|_| ())
    }

    async fn inventory(&self) -> Result<Arc<HashMap<String, bool>>, PricingRejection> {
        if let Some(fresh) = self.inventory.read().await.as_ref()
            && fresh.fetched_at.elapsed() < INVENTORY_TTL
        {
            return Ok(fresh.priced.clone());
        }
        let _refresh = self.refresh.lock().await;
        if let Some(fresh) = self.inventory.read().await.as_ref()
            && fresh.fetched_at.elapsed() < INVENTORY_TTL
        {
            return Ok(fresh.priced.clone());
        }
        let response = self
            .get("model/info")
            .await
            .map_err(|_| PricingRejection::InventoryUnavailable)?;
        let priced = parse_inventory(&response).ok_or(PricingRejection::InventoryUnavailable)?;
        let priced = Arc::new(priced);
        *self.inventory.write().await = Some(CachedInventory {
            priced: priced.clone(),
            fetched_at: Instant::now(),
        });
        Ok(priced)
    }

    async fn verify(&self, routes: Vec<String>) -> Result<(), PricingRejection> {
        let inventory = self.inventory().await?;
        let unpriced: Vec<_> = routes
            .into_iter()
            .filter(|route| inventory.get(route) != Some(&true))
            .collect();
        if unpriced.is_empty() {
            Ok(())
        } else {
            Err(PricingRejection::Untracked(unpriced))
        }
    }

    async fn spend(&self, tag: &str) -> Result<f64, Fail> {
        let rows = self.get("spend/tags").await.map_err(|_| {
            Fail::Py(
                "BudgetSpendUnavailable",
                "LiteLLM spend query failed".into(),
            )
        })?;
        let rows = rows.as_array().ok_or_else(|| {
            Fail::Py(
                "BudgetSpendUnavailable",
                "LiteLLM spend response was invalid".into(),
            )
        })?;
        for row in rows {
            if row.get("individual_request_tag").and_then(Value::as_str) == Some(tag) {
                return row
                    .get("total_spend")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| {
                        Fail::Py(
                            "BudgetSpendUnavailable",
                            "LiteLLM spend row was invalid".into(),
                        )
                    });
            }
        }
        Ok(0.0)
    }

    pub fn pricing_verifier(self: &Arc<Self>) -> PricingVerifier {
        let source = self.clone();
        Arc::new(move |routes| {
            let source = source.clone();
            Box::pin(async move { source.verify(routes).await }) as BoxFuture<'static, _>
        })
    }

    pub fn spend_reader(self: &Arc<Self>) -> SpendReader {
        let source = self.clone();
        Arc::new(move |tag| {
            let source = source.clone();
            Box::pin(async move { source.spend(&tag).await }) as BoxFuture<'static, _>
        })
    }
}

fn parse_inventory(body: &Value) -> Option<HashMap<String, bool>> {
    let rows = body.get("data")?.as_array()?;
    let mut routes = HashMap::new();
    for row in rows {
        let name = row.get("model_name")?.as_str()?;
        let priced = row
            .get("model_info")
            .and_then(Value::as_object)
            .is_some_and(|info| {
                ["input_cost_per_token", "output_cost_per_token"]
                    .iter()
                    .all(|field| {
                        info.get(*field)
                            .and_then(Value::as_f64)
                            .is_some_and(|cost| cost.is_finite() && cost > 0.0)
                    })
            });
        routes
            .entry(name.to_owned())
            .and_modify(|all_priced| *all_priced &= priced)
            .or_insert(priced);
    }
    Some(routes)
}

#[cfg(test)]
mod tests;
