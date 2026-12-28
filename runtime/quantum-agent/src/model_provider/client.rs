//! The model client of the runtime: `ChatOpenAi` with the request and answer
//! rules of the selected model's family.

use std::sync::Arc;

use quantum_agent_harness::prelude::{ChatModel, ChatOpenAi, Fail};
use quantum_agent_harness::quantum_agent_llm::chat_model::{
    ModelRequest, StructuredOptions, ToolSpec,
};
use quantum_agent_harness::quantum_agent_llm::openai::{ApiKey, Streaming};
use serde_json::{Map, Value};

use super::transport::{Key, Transport};
use super::{Family, buffers_tool_calls, disabled_params, errors};
use crate::python_tool::python_error;

/// The key that `ChatOpenAi` read when it was built from `source`.
pub(crate) fn read_key(source: &ApiKey) -> Key {
    match source {
        ApiKey::None => Ok(None),
        ApiKey::Env(name) => std::env::var(name)
            .map(Some)
            .map_err(|_| python_error("OpenAIError", format!("{name} is no longer set"))),
        ApiKey::File(path) => std::fs::read_to_string(path)
            .map(|key| Some(key.trim().to_owned()))
            .map_err(|error| {
                let message = format!(
                    "cannot read the API key file {}: {}",
                    path.display(),
                    error.kind()
                );
                python_error("OpenAIError", message)
            }),
    }
}

#[derive(Clone)]
pub(crate) struct ProviderModel {
    model: ChatOpenAi,
    family: Family,
    /// Only for families whose answers hold a field that must be kept.
    transport: Option<Arc<Transport>>,
}

impl ProviderModel {
    pub(crate) fn new(model: ChatOpenAi, key: Key) -> Self {
        let family = Family::of(&model.config().model);
        let transport = family
            .kept_field()
            .map(|_| Arc::new(Transport::new(model.config(), key)));
        Self {
            model,
            family,
            transport,
        }
    }

    pub(crate) fn model(&self) -> &ChatOpenAi {
        &self.model
    }

    fn name(&self) -> &str {
        &self.model.config().model
    }

    /// The client for one call, with the family's fields in the body.
    fn bound(&self, messages: &[Value]) -> Result<ChatOpenAi, Fail> {
        let config = self.model.config();
        let mut settings = Map::new();
        let fields = self.family.body_fields(messages)?;
        if fields.is_empty() {
            return Ok(self.model.clone());
        }
        settings.insert("extra_body".into(), fields.into());
        if self.family == Family::DeepSeekThinking
            && config.reasoning_effort.is_none()
            && !config.model_kwargs.contains_key("reasoning_effort")
        {
            settings.insert("reasoning_effort".into(), "high".into());
        }
        self.model.bind(&settings)
    }

    fn streams(&self, request: &ModelRequest) -> bool {
        match self.model.config().streaming {
            Streaming::Auto => request.streaming(),
            Streaming::Always => true,
            Streaming::Never => false,
        }
    }

    fn buffers(&self, tools: bool) -> bool {
        tools && buffers_tool_calls(self.name())
    }

    /// Python neither keeps nor sends back thinking blocks for other families,
    /// but `ChatOpenAi` does both for any model.
    fn forget_thinking(&self, message: &mut Value) {
        if self.family != Family::ClaudeAdaptive
            && let Some(kwargs) = message
                .get_mut("additional_kwargs")
                .and_then(Value::as_object_mut)
        {
            kwargs.shift_remove("thinking_blocks");
        }
    }

    /// Keeps a caller from setting what the model refuses.
    fn drop_disabled(&self, request: &mut ModelRequest) {
        for name in disabled_params(self.name()) {
            request.bind_kwargs.remove(*name);
        }
    }

    async fn dispatch(&self, mut request: ModelRequest) -> Result<Value, Fail> {
        self.drop_disabled(&mut request);
        for message in &mut request.messages {
            self.forget_thinking(message);
        }
        let model = self.bound(&request.messages)?;
        let tools = !request.tools.is_empty()
            || !request.builtin_tools().is_empty()
            || !self.model.config().builtin_tools.is_empty();
        let buffered = self.buffers(tools);
        let stream = !buffered && self.streams(&request);
        match &self.transport {
            // Python keeps no thinking blocks of a streamed answer either.
            Some(transport) if !stream || self.family == Family::DeepSeekThinking => {
                transport.invoke(self.family, &model, request, stream).await
            }
            _ if buffered => {
                request.extend_metadata(&model.ls_params());
                let events = request.stream_handle();
                let mut message = whole(&model)?.invoke(unstreamed(request)).await?;
                events.emit_final(&mut message);
                Ok(message)
            }
            _ => model.invoke(request).await,
        }
    }

    pub(crate) async fn invoke(&self, request: ModelRequest) -> Result<Value, Fail> {
        let mut message = self
            .dispatch(request)
            .await
            .map_err(|error| errors::explain(error, self.name()))?;
        self.forget_thinking(&mut message);
        if let Some(line) = attribution(self.name(), &message) {
            eprintln!("{line}");
        }
        Ok(message)
    }

    pub(crate) async fn invoke_structured(
        &self,
        mut request: ModelRequest,
        schema: Value,
        options: StructuredOptions,
    ) -> Result<Value, Fail> {
        self.drop_disabled(&mut request);
        for message in &mut request.messages {
            self.forget_thinking(message);
        }
        let answer = match self.bound(&request.messages) {
            Ok(model) => model.invoke_structured_with(request, schema, options).await,
            Err(error) => Err(error),
        };
        answer.map_err(|error| errors::explain(error, self.name()))
    }

    pub(crate) fn bind_tools(&self, tools: &[ToolSpec], builtin: &[Value]) -> Result<(), Fail> {
        self.model.bind_tools_with_builtin(tools, builtin)
    }
}

/// `model` with streaming left to the request.
fn whole(model: &ChatOpenAi) -> Result<ChatOpenAi, Fail> {
    model.bind(&Map::from_iter([("streaming".into(), false.into())]))
}

/// The same request without a place to stream to.
fn unstreamed(request: ModelRequest) -> ModelRequest {
    let builtin = request.builtin_tools().to_vec();
    ModelRequest::new(request.messages, request.tools)
        .with_builtin_tools(builtin)
        .with_bind_kwargs(request.bind_kwargs)
}

/// A log line when the proxy answered with another model than the one asked
/// for. The served name comes from the provider, so control characters go.
pub(super) fn attribution(requested: &str, message: &Value) -> Option<String> {
    let metadata = message.get("response_metadata")?;
    let named = |key: &str| {
        let name = metadata.get(key).and_then(Value::as_str);
        name.filter(|name| !name.is_empty())
    };
    let served = named("model_name").or_else(|| named("model"))?;
    let served: String = served.chars().filter(|ch| !ch.is_control()).collect();
    (served != requested).then(|| format!("llm.attribution requested={requested} served={served}"))
}
