//! Per-run and per-role model selection for the local agent graph.

use std::sync::Arc;

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next};
use quantum_agent_harness::prelude::{
    CVal, Channel, ChatModel, ChatOpenAi, Fail, ModelInfo, OpenAiConfig, StateKey,
};
use serde_json::{Map, Value};

type ModelFactory =
    Arc<dyn Fn(&str) -> Result<(Arc<dyn ChatModel>, ModelInfo), Fail> + Send + Sync>;

pub(crate) fn instantiate_openai(
    template: &OpenAiConfig,
    model_id: &str,
) -> Result<(ChatOpenAi, ModelInfo), Fail> {
    let mut config = template.clone();
    config.model = model_id.into();
    let model = ChatOpenAi::new(config)?;
    let info = ModelInfo::openai(&model, None);
    Ok((model, info))
}

pub struct ModelOverrideMiddleware {
    role: String,
    factory: ModelFactory,
}

impl ModelOverrideMiddleware {
    /// Clone the configured OpenAI-compatible proxy settings for each selected
    /// model. The original graph model and other runs remain untouched.
    pub fn openai(role: String, template: OpenAiConfig) -> Self {
        let factory: ModelFactory = Arc::new(move |model_id| {
            let (model, info) = instantiate_openai(&template, model_id)?;
            Ok((Arc::new(model), info))
        });
        Self { role, factory }
    }

    #[cfg(test)]
    fn with_factory(role: String, factory: ModelFactory) -> Self {
        Self { role, factory }
    }
}

impl Middleware for ModelOverrideMiddleware {
    fn name(&self) -> String {
        "ModelOverrideMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        ["model_override", "model_overrides"]
            .into_iter()
            .map(|key| {
                (
                    key.into(),
                    Channel::BinOp {
                        reducer: Arc::new(|current: &CVal, update: &CVal| {
                            Ok(if update.to_value().is_null() {
                                current.clone()
                            } else {
                                update.clone()
                            })
                        }),
                        init: None,
                    }
                    .into(),
                )
            })
            .collect()
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let selected = selected_model(&request, &self.role);
            if let Some(model_id) = selected {
                let (model, info) = (self.factory)(&model_id)?;
                request.model = model;
                request.model_info = info;
            }
            next.run(request).await
        })
    }
}

pub(crate) fn selected_model(request: &ModelCall, role: &str) -> Option<String> {
    request
        .ctx
        .context()
        .and_then(Value::as_object)
        .and_then(|context| select(context, role))
        .or_else(|| select(&request.state, role))
}

fn select(container: &Map<String, Value>, role: &str) -> Option<String> {
    container
        .get("model_overrides")
        .and_then(Value::as_object)
        .and_then(|models| models.get(role))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            container
                .get("model_override")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use quantum_agent_harness::prelude::*;
    use quantum_agent_harness::quantum_agent::checkpoint::value::BoxFut;
    use quantum_agent_harness::quantum_agent_llm::chat_model::ModelRequest;
    use quantum_agent_harness::quantum_agent_llm::openai::ApiKey;
    use serde_json::json;

    use crate::agent::{AgentBuild, build_agent};

    struct CaptureModel(Arc<Mutex<Vec<String>>>);

    impl ChatModel for CaptureModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            let seen = self.0.clone();
            Box::pin(async move {
                seen.lock().expect("models").push("default".into());
                Ok(messages::ai("done", None, &[]))
            })
        }
    }

    struct SelectedModel {
        id: String,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl ChatModel for SelectedModel {
        fn invoke(&self, _request: ModelRequest) -> BoxFut<Result<Value, Fail>> {
            let id = self.id.clone();
            let seen = self.seen.clone();
            Box::pin(async move {
                seen.lock().expect("models").push(id);
                Ok(messages::ai("done", None, &[]))
            })
        }
    }

    #[tokio::test]
    async fn role_and_context_selection_is_scoped_to_each_run() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let factory_seen = seen.clone();
        let factory: ModelFactory = Arc::new(move |id| {
            Ok((
                Arc::new(SelectedModel {
                    id: id.into(),
                    seen: factory_seen.clone(),
                }),
                ModelInfo {
                    name: Some(id.into()),
                    ..Default::default()
                },
            ))
        });
        let graph = Arc::new(
            build_agent(AgentBuild {
                model: Arc::new(CaptureModel(seen.clone())),
                role: "recon".into(),
                system_prompt: "Test specialist".into(),
                backend: Arc::new(StateBackend),
                subagents: vec![],
                tools: vec![],
                model_info: ModelInfo::default(),
                step_budget: None,
                budget: None,
                sandbox_notification: None,
                model_override: Some(Arc::new(ModelOverrideMiddleware::with_factory(
                    "recon".into(),
                    factory,
                ))),
                run_controls: None,
            })
            .expect("graph"),
        );
        let input = json!({"messages": [{"role": "user", "content": "continue"}],
            "model_override": "global", "model_overrides": {"recon": "role", "exploit": "other"}});
        graph.invoke(input.clone()).await.expect("state selection");
        invoke(
            &graph,
            &Saver::memory(),
            "context-priority",
            Input::Value(input),
            &RunOpts {
                context: Some(json!({"model_override": "context"})),
                ..Default::default()
            },
            &mut |_| {},
        )
        .await
        .expect("context selection");
        graph
            .invoke(json!({"messages": [{"role": "user", "content": "continue"}]}))
            .await
            .expect("default selection");
        assert_eq!(
            *seen.lock().expect("models"),
            ["role", "context", "default"]
        );
    }

    #[test]
    fn selection_ignores_empty_role_entry_and_prefers_context_container() {
        let container = json!({"model_overrides": {"recon": "  "}, "model_override": " global "});
        assert_eq!(
            select(container.as_object().expect("object"), "recon"),
            Some("global".into())
        );
        assert_eq!(
            select(container.as_object().expect("object"), "exploit"),
            Some("global".into())
        );
    }

    #[test]
    fn model_swap_preserves_proxy_protocol_and_request_settings() {
        let directory = tempfile::tempdir().expect("key directory");
        let key_file = directory.path().join("key");
        std::fs::write(&key_file, "local-test-key").expect("key file");
        let mut template =
            OpenAiConfig::new("http://127.0.0.1:9999/v1", "default").api_key_file(&key_file);
        template.temperature = Some(0.4);
        template.max_tokens = Some(2048);
        template.max_retries = 5;
        template.default_headers = vec![("X-Test-Proxy".into(), "local".into())];
        let (model, info) =
            instantiate_openai(&template, "provider/new-model").expect("selected model");
        assert_eq!(info.name.as_deref(), Some("provider/new-model"));
        assert_eq!(info.max_output_tokens, Some(2048));
        assert!(info.openai_compatible);
        let actual = model.config();
        assert_eq!(actual.model, "provider/new-model");
        assert_eq!(actual.base_url, "http://127.0.0.1:9999/v1");
        assert_eq!(actual.temperature, Some(0.4));
        assert_eq!(actual.max_tokens, Some(2048));
        assert_eq!(actual.max_retries, 5);
        assert_eq!(actual.default_headers[0].0, "X-Test-Proxy");
        assert!(matches!(&actual.api_key, ApiKey::File(path) if path == &key_file));
        assert_eq!(template.model, "default");
    }
}
