//! Checkpoint-scoped runtime controls and per-run model fallback.

pub mod summarization;

use std::{collections::HashSet, sync::Arc};

use quantum_agent_harness::agents::{Fut, Middleware, ModelCall, ModelResult, Next, messages};
use quantum_agent_harness::prelude::{
    CVal, Channel, ChatModel, Fail, ModelInfo, OpenAiConfig, StateKey,
};
use serde_json::{Map, Value, json};

use crate::model_override::{instantiate_openai, selected_model};

type ModelFactory =
    Arc<dyn Fn(&str) -> Result<(Arc<dyn ChatModel>, ModelInfo), Fail> + Send + Sync>;

fn invalid(reason: &str) -> Fail {
    Fail::Py("ValueError", format!("invalid run_controls: {reason}"))
}

fn validate(value: &Map<String, Value>) -> Result<(), Fail> {
    for (key, setting) in value {
        match key.as_str() {
            "fallback_models" => {
                if setting.is_null() {
                    continue;
                }
                let models = setting
                    .as_array()
                    .ok_or_else(|| invalid("fallback_models must be an array or null"))?;
                if models.len() > 8 {
                    return Err(invalid("fallback_models exceeds eight entries"));
                }
                let mut unique = HashSet::new();
                for model in models {
                    let id = model
                        .as_str()
                        .ok_or_else(|| invalid("fallback model ID must be a string"))?;
                    if id.is_empty()
                        || id.len() > 256
                        || !id.as_bytes()[0].is_ascii_alphanumeric()
                        || !id.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric()
                                || matches!(byte, b'.' | b'_' | b':' | b'/' | b'+' | b'@' | b'-')
                        })
                    {
                        return Err(invalid("fallback model ID has invalid characters"));
                    }
                    if !unique.insert(id) {
                        return Err(invalid("fallback model IDs must be unique"));
                    }
                }
            }
            "effort"
                if matches!(
                    setting.as_str(),
                    Some("auto" | "low" | "medium" | "high" | "max")
                ) => {}
            "effort" => return Err(invalid("effort must be auto, low, medium, high or max")),
            "autocompact" if setting == "auto" => {}
            "autocompact"
                if setting
                    .as_i64()
                    .is_some_and(|n| (1024..=10_000_000).contains(&n)) => {}
            "autocompact" => {
                return Err(invalid(
                    "autocompact must be auto or an integer from 1024 to 10000000",
                ));
            }
            _ => return Err(invalid("unknown setting")),
        }
    }
    Ok(())
}

pub fn merge(current: &Value, update: &Value) -> Result<Value, Fail> {
    let mut merged = match current {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return Err(invalid("must be an object")),
    };
    match update {
        Value::Null => {}
        Value::Object(map) => merged.extend(map.clone()),
        _ => return Err(invalid("must be an object")),
    }
    validate(&merged)?;
    Ok(Value::Object(merged))
}

pub(crate) fn read(request: &ModelCall) -> Result<Map<String, Value>, Fail> {
    let state = request.state.get("run_controls").unwrap_or(&Value::Null);
    let context = request
        .ctx
        .context()
        .and_then(Value::as_object)
        .and_then(|value| value.get("run_controls"))
        .unwrap_or(&Value::Null);
    let merged = merge(state, context)?;
    Ok(merged.as_object().expect("merge returns an object").clone())
}

fn emit_status(request: &ModelCall, role: &str, controls: &Map<String, Value>) {
    let Some(model) = request.model_info.name.as_deref() else {
        return;
    };
    let effort = request
        .model_settings
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .unwrap_or("provider default");
    let context_window = request
        .model_info
        .profile
        .as_ref()
        .and_then(|profile| profile.get("max_input_tokens"))
        .and_then(Value::as_i64)
        .filter(|tokens| *tokens > 0);
    request.ctx.write(json!({
        "type": "runtime_status",
        "agent": role,
        "model": model,
        "effort": effort,
        "autocompact": controls.get("autocompact").cloned().unwrap_or_else(|| json!("auto")),
        "context_tokens": messages::count_tokens_approximately(request.messages.as_slice(), None, false),
        "context_window": context_window,
    }));
}

fn provider_failure(error: &Fail) -> bool {
    matches!(error, Fail::Py(kind, _) if matches!(*kind,
        "OpenAIError" | "OpenAITimeoutError" | "LLMTimeoutError" | "OpenAIConnectionError"
        | "OpenAIRateLimitError"
        | "OpenAIAPIError" | "OpenAIStreamServerError" | "OpenAIModelNotFoundError"
        | "OpenAIContextOverflowError" | "OpenAIAPIContextOverflowError"
        | "OpenAIInvalidRequestError" | "OpenAIAuthenticationError"
        | "OpenAIPermissionDeniedError" | "APIStatusError" | "APIError"
        | "ConflictError" | "UnprocessableEntityError"))
}

pub struct RunControlsMiddleware {
    role: String,
    factory: ModelFactory,
    default_fallbacks: Vec<String>,
}

impl RunControlsMiddleware {
    pub fn openai(role: String, template: OpenAiConfig) -> Self {
        let factory: ModelFactory = Arc::new(move |id| {
            let (model, info) = instantiate_openai(&template, id)?;
            Ok((crate::llm_timeout::share_openai_model(model), info))
        });
        Self {
            role,
            factory,
            default_fallbacks: Vec::new(),
        }
    }

    pub fn openai_with_defaults(
        role: String,
        template: OpenAiConfig,
        default_fallbacks: Vec<String>,
    ) -> Self {
        let mut middleware = Self::openai(role, template);
        middleware.default_fallbacks = default_fallbacks;
        middleware
    }

    #[cfg(test)]
    fn with_factory(role: String, factory: ModelFactory) -> Self {
        Self {
            role,
            factory,
            default_fallbacks: Vec::new(),
        }
    }
}

impl Middleware for RunControlsMiddleware {
    fn name(&self) -> String {
        "RunControlsMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        vec![(
            "run_controls".into(),
            Channel::BinOp {
                reducer: Arc::new(|current: &CVal, update: &CVal| {
                    merge(&current.to_value(), &update.to_value()).map(CVal::json)
                }),
                init: None,
            }
            .into(),
        )]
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
            let controls = read(&request)?;
            if let Some(effort) = controls.get("effort").and_then(Value::as_str)
                && effort != "auto"
            {
                request
                    .model_settings
                    .insert("reasoning_effort".into(), json!(effort));
            }
            let fallbacks = if controls.contains_key("fallback_models") {
                controls
                    .get("fallback_models")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            } else if selected_model(&request, &self.role).is_some() {
                Vec::new()
            } else {
                self.default_fallbacks
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect()
            };
            emit_status(&request, &self.role, &controls);
            let mut result = next.run(request.clone()).await;
            for (index, model_id) in fallbacks.iter().enumerate() {
                let Err(error) = &result else { break };
                if !provider_failure(error) {
                    break;
                }
                let id = model_id.as_str().expect("validated model ID");
                let (model, info) = match (self.factory)(id) {
                    Ok(selected) => selected,
                    Err(error) if provider_failure(&error) => {
                        result = Err(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let mut attempt = request.clone();
                attempt.model = model;
                attempt.model_info = info;
                emit_status(&attempt, &self.role, &controls);
                attempt.ctx.write(json!({
                    "type": "model_fallback_engaged",
                    "agent": self.role,
                    "model": id,
                    "attempt": index + 1,
                }));
                result = next.run(attempt).await;
            }
            result
        })
    }
}

#[cfg(test)]
mod tests;
