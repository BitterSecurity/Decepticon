//! Provider gate and JSON result for the sandbox web search command.

use std::future::Future;

use serde_json::{Value, json};

use crate::planner::DeviceClass;
use crate::providers::{Provider, SearchResponse};
use crate::reporting::FetchResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    pub timeout: i64,
    pub max_attempts: i64,
    pub enable_playwright: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SearchFetchRequest {
    pub url: String,
    pub device_class: DeviceClass,
    pub scope: SearchScope,
    pub timeout: i64,
    pub max_attempts: i64,
    pub enable_playwright: bool,
    pub enable_phase0: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchScope {
    ProviderAllowlist,
}

pub struct SearchCommandOutput {
    pub envelope: Value,
    pub exit_code: i32,
}

fn python_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::from(quote);
    for character in value.chars() {
        match character {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            other if other == quote => {
                result.push('\\');
                result.push(other);
            }
            other if other.is_control() => result.push_str(&format!("\\x{:02x}", other as u32)),
            other => result.push(other),
        }
    }
    result.push(quote);
    result
}

pub async fn search_envelope<F, Fut>(
    provider_name: &str,
    query: &str,
    options: SearchOptions,
    fetch: F,
) -> SearchCommandOutput
where
    F: FnOnce(SearchFetchRequest) -> Fut,
    Fut: Future<Output = FetchResult>,
{
    let Some(provider) = Provider::from_name(provider_name) else {
        return SearchCommandOutput {
            envelope: json!({
                "provider": provider_name,
                "query": query,
                "hits": [],
                "error": format!(
                    "provider {} not in allowlist ['duckduckgo']",
                    python_repr(provider_name)
                ),
                "count": 0,
            }),
            exit_code: 1,
        };
    };

    let result = fetch(SearchFetchRequest {
        url: provider.query_url(query),
        device_class: DeviceClass::Desktop,
        scope: SearchScope::ProviderAllowlist,
        timeout: options.timeout,
        max_attempts: options.max_attempts,
        enable_playwright: options.enable_playwright,
        enable_phase0: false,
    })
    .await;
    let mut response = SearchResponse::new(provider, query);
    let exit_code = if result.ok {
        response.hits = provider.parse(&result.content);
        0
    } else {
        response.error = Some(format!("provider fetch failed: {}", result.summary));
        1
    };
    SearchCommandOutput {
        envelope: serde_json::to_value(response).expect("SearchResponse contains only JSON values"),
        exit_code,
    }
}
