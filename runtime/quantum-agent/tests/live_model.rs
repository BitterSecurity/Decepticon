use std::{collections::BTreeSet, env, fs, time::Duration};

use decepticon_quantum_runtime::model_inventory::fetch_proxy_routes;
use decepticon_quantum_runtime::role_models::RoleModelCatalog;
use quantum_agent_harness::prelude::{ChatModel, ChatOpenAi, OpenAiConfig};
use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
use serde_json::{Value, json};

fn required(name: &str) -> String {
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| panic!("{name} must be set to run the live model test"))
}

fn has_content(message: &Value) -> bool {
    match message.get("content") {
        Some(Value::String(content)) => !content.trim().is_empty(),
        Some(Value::Array(parts)) => parts.iter().any(|part| match part {
            Value::String(content) => !content.trim().is_empty(),
            Value::Object(object) => object
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty()),
            _ => false,
        }),
        _ => false,
    }
}

#[tokio::test]
#[ignore = "requires a running LiteLLM proxy with only the test Ollama model registered"]
async fn live_ollama_only_inventory_selects_local_model() {
    let base_url = required("DECEPTICON_LIVE_MODEL_BASE_URL");
    let key = required("DECEPTICON_LIVE_MODEL_KEY");
    let model = required("OLLAMA_MODEL");
    let expected = format!("ollama_chat/{model}");
    let routes = fetch_proxy_routes(&base_url, &key)
        .await
        .expect("authenticated LiteLLM inventory");
    assert_eq!(routes, BTreeSet::from([expected.clone()]));
    let selected = RoleModelCatalog::builtin()
        .resolve_with_routes(
            &|name| (name == "OLLAMA_MODEL").then(|| model.clone()),
            &routes,
        )
        .expect("Ollama-only proxy inventory selects roles");
    for assignment in selected.values() {
        assert_eq!(assignment.primary, expected);
        assert!(assignment.fallbacks.is_empty());
    }
}

#[tokio::test]
#[ignore = "requires a live OpenAI-compatible provider and an API key file"]
async fn configured_role_completes_with_real_model() {
    let base_url = required("DECEPTICON_LIVE_MODEL_BASE_URL");
    let explicit_model = env::var("DECEPTICON_LIVE_MODEL_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let key_file = required("DECEPTICON_LIVE_MODEL_KEY_FILE");
    let role = env::var("DECEPTICON_LIVE_MODEL_ROLE").unwrap_or_else(|_| "decepticon".into());

    assert!(
        fs::read_to_string(&key_file).is_ok_and(|key| !key.trim().is_empty()),
        "DECEPTICON_LIVE_MODEL_KEY_FILE must name a readable nonempty file"
    );
    if explicit_model.is_none() {
        assert_eq!(
            env::var("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE").as_deref(),
            Ok("litellm"),
            "profile-selected aliases require DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm"
        );
    }
    let env = |key: &str| match key {
        "DECEPTICON_FORCED_MODEL" | "DECEPTICON_DESKTOP_MODEL" => None,
        "DECEPTICON_QUANTUM_MODEL" => explicit_model.clone(),
        _ => env::var(key).ok(),
    };
    let catalog = RoleModelCatalog::builtin();
    let assignments =
        if env::var("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE").as_deref() == Ok("litellm") {
            let key = fs::read_to_string(&key_file).expect("read proxy key");
            let routes = fetch_proxy_routes(&base_url, &key)
                .await
                .expect("proxy inventory");
            catalog.resolve_with_routes(&env, &routes)
        } else {
            catalog.resolve(&env)
        }
        .expect("role model assignment must resolve");
    let assignment = assignments
        .get(&role)
        .unwrap_or_else(|| panic!("unknown DECEPTICON_LIVE_MODEL_ROLE: {role}"));
    if let Some(model_name) = &explicit_model {
        assert_eq!(&assignment.primary, model_name);
    }
    let mut config =
        OpenAiConfig::new(base_url.clone(), assignment.primary.clone()).api_key_file(key_file);
    config.temperature = Some(assignment.temperature);
    let model = ChatOpenAi::new(config).expect("real model client must initialize");
    let endpoint = url::Url::parse(&base_url).expect("live model URL must parse");
    eprintln!(
        "live model request: mode={} role={role} model={} endpoint={}://{}",
        if explicit_model.is_some() {
            "explicit"
        } else {
            "profile"
        },
        assignment.primary,
        endpoint.scheme(),
        endpoint.host_str().unwrap_or("unknown")
    );

    let request = ModelRequest::new(
        vec![
            json!({"role":"user", "content":"Reply with one short sentence confirming that you can respond."}),
        ],
        Vec::new(),
    );
    let response = tokio::time::timeout(Duration::from_secs(90), model.invoke(request))
        .await
        .expect("live model did not respond within 90 seconds")
        .expect("live model request failed");
    assert!(
        has_content(&response),
        "live model returned no assistant content"
    );
}
