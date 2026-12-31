//! Launcher engagement state and request binding for the local graph.

mod binding;
mod injection;
mod report_scope;
pub mod scope;

use std::sync::Arc;

use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, StateUpdate, content_blocks,
    system_message,
};
use quantum_agent_harness::prelude::{CVal, Channel, Fail, StateKey};
use quantum_agent_harness::quantum_agent::runtime::NodeCtx;
use quantum_agent_harness::quantum_agent_llm::tool_node::{
    ToolCallRequest, ToolCallWrapper, ToolExecute,
};
use serde_json::{Map, Value, json};

pub struct EngagementContextMiddleware;

/// The slug the launcher bound this process to. The binding check rejects any other.
pub(crate) fn bound_engagement() -> Option<String> {
    std::env::var("DECEPTICON_RUNTIME_ENGAGEMENT")
        .ok()
        .filter(|value| !value.is_empty())
}

const CONTEXT_CHANNELS: [&str; 12] = [
    "engagement_name",
    "workspace_path",
    "kg_engagement",
    "language",
    "target_type",
    "target_value",
    "authorization_confirmed",
    "target_url",
    "target_extra_ports",
    "vulnerability_tags",
    "flag_format",
    "mission_brief",
];

fn configurable(context: Option<&Value>) -> Option<&Map<String, Value>> {
    let context = context?.as_object()?;
    match context.get("configurable") {
        Some(value) => value.as_object(),
        None => Some(context),
    }
}

fn nonempty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn hydrate(state: &Map<String, Value>, config: &Map<String, Value>) -> StateUpdate {
    let mut updates = Vec::new();
    for key in [
        "engagement_name",
        "workspace_path",
        "language",
        "target_type",
        "target_value",
    ] {
        if nonempty_string(state.get(key)).is_none()
            && let Some(value) = nonempty_string(config.get(key))
        {
            updates.push((key.into(), json!(value)));
        }
    }
    if let Some(confirmed) = config
        .get("authorization_confirmed")
        .and_then(Value::as_bool)
        && state
            .get("authorization_confirmed")
            .and_then(Value::as_bool)
            != Some(confirmed)
    {
        updates.push(("authorization_confirmed".into(), json!(confirmed)));
    }
    if let Some(label) = nonempty_string(config.get("kg_engagement"))
        && nonempty_string(state.get("kg_engagement")) != Some(label)
    {
        updates.push(("kg_engagement".into(), json!(label)));
    }
    updates
}

impl Middleware for EngagementContextMiddleware {
    fn name(&self) -> String {
        "EngagementContextMiddleware".into()
    }

    fn channels(&self) -> Vec<(String, StateKey)> {
        CONTEXT_CHANNELS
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

    fn has_before_agent(&self) -> bool {
        true
    }

    fn before_agent<'a>(
        &'a self,
        state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let empty = Map::new();
            let config = configurable(ctx.context()).unwrap_or(&empty);
            binding::assert_runtime_binding(state, config)?;
            let updates = hydrate(state, config);
            Ok((!updates.is_empty()).then_some(updates))
        })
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
            let empty = Map::new();
            let config = configurable(request.ctx.context()).unwrap_or(&empty);
            binding::assert_runtime_binding(&request.state, config)?;
            let injected = injection::render(&request.state);
            if !injected.is_empty() {
                let mut blocks = content_blocks(request.system.as_ref());
                blocks.push(json!({"type": "text", "text": injected}));
                request.system = Some(system_message(json!(blocks)));
            }
            next.run(request).await
        })
    }

    fn tool_wrapper(&self) -> Option<ToolCallWrapper> {
        Some(Arc::new(
            |request: ToolCallRequest, execute: ToolExecute| {
                Box::pin(async move {
                    let empty = Map::new();
                    let state = request.state.as_object().unwrap_or(&empty);
                    let config = configurable(request.runtime.ctx.context()).unwrap_or(&empty);
                    binding::assert_runtime_binding(state, config)?;
                    let tool = request.tool.as_ref().map_or("", |tool| tool.name());
                    // The tools read their partition from the state themselves.
                    report_scope::trusted_tool_scope(
                        tool,
                        &request.state,
                        request.runtime.ctx.context(),
                    )?;
                    execute(request).await
                })
            },
        ))
    }
}

#[cfg(test)]
mod tests;
