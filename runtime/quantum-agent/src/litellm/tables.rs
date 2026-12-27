//! Tables of providers and subscription routes. `tests/unit/llm/`
//! `test_rust_litellm_parity.py` generates the file from
//! `config/litellm_dynamic_config.py` and fails when they differ.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tables {
    /// The variable that holds the API key of a provider.
    pub(super) key_env: BTreeMap<String, String>,
    /// The variables that may hold it, for providers with several.
    pub(super) key_env_aliases: BTreeMap<String, Vec<String>>,
    /// The base URL and key variable of an OpenAI-compatible gateway.
    pub(super) gateways: BTreeMap<String, (String, String)>,
    pub(super) extra_params: BTreeMap<String, Map<String, Value>>,
    pub(super) no_api_key: BTreeSet<String>,
    pub(super) oauth_rejected: BTreeSet<String>,
    pub(super) subscription_prefixes: BTreeSet<String>,
    pub(super) allowed: BTreeSet<String>,
    pub(super) opencode_go_headers: Map<String, Value>,
    /// Routes and fallbacks by the variable that turns them on.
    pub(super) subscriptions: IndexMap<String, Subscription>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscription {
    pub(super) routes: Vec<Value>,
    pub(super) fallbacks: Vec<Value>,
}

pub(super) static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let text = include_str!("../../assets/litellm_tables.json");
    serde_json::from_str(text).expect("the bundled file is checked by tests")
});
