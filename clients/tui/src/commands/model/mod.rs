//! `/model`: choose the model for this session's next messages.

pub mod availability;
mod catalog;
mod current_prod_models;
mod routes;

use std::rc::Rc;
use std::time::Duration;

use indexmap::{IndexMap, IndexSet};

use super::types::{Command, CommandContext, Context, Picker, PickerOption};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::Request;
use crate::js;
use crate::signal::AbortSignal;
use availability::{Environment, configured_model_groups, model_environment};
use catalog::SUPPORTED_MODELS;
use current_prod_models::CURRENT_PROD_MODELS;

const MISSING_KEY: &str = "LITELLM_MASTER_KEY is required for LiteLLM route lookup";
const INVALID_LIST: &str = "LiteLLM route lookup returned an invalid model list";
const HTTP_FAILURE: &str = "LiteLLM route lookup returned HTTP ";

pub const MODEL: Command = Command {
    name: "model",
    description: "Show or change the LLM model for this session",
    aliases: &[],
    argument_hint: Some("[<model-id> | clear]"),
    is_hidden: false,
    complete: Some(complete),
    execute: |args, context| Box::pin(async move { run(js::trim(&args), &context).await }),
};

fn configured(env: &Environment) -> IndexMap<String, Vec<String>> {
    configured_model_groups(
        SUPPORTED_MODELS.iter().chain(CURRENT_PROD_MODELS).copied(),
        env,
    )
}

fn complete(host: &Host, args: &str) -> Vec<String> {
    let models = configured(&model_environment(&host.env))
        .into_values()
        .flatten();
    std::iter::once("clear".into())
        .chain(models)
        .filter(|id| id.starts_with(args))
        .collect()
}

/// Routes registered on the LiteLLM proxy.
async fn registered_models(host: &Host, env: &Environment) -> Result<IndexSet<String>> {
    let setting = |name: &str| env.get(name).filter(|value| !value.is_empty()).cloned();
    let key = env
        .get("LITELLM_MASTER_KEY")
        .map(|key| js::trim(key))
        .unwrap_or_default();
    if key.is_empty() {
        return Err(Error::new(MISSING_KEY));
    }
    let base = setting("DECEPTICON_LITELLM_URL").or_else(|| setting("DECEPTICON_LLM__PROXY_URL"));
    let base = base.unwrap_or_else(|| {
        format!(
            "http://127.0.0.1:{}",
            setting("LITELLM_PORT").unwrap_or_else(|| "4000".into())
        )
    });
    let request = Request::get(format!(
        "{}/v1/models",
        base.strip_suffix('/').unwrap_or(&base)
    ))
    .header("authorization", format!("Bearer {key}"));
    let response = host
        .http
        .fetch(request, &AbortSignal::timeout(Duration::from_secs(5)))
        .await?;
    if !response.ok() {
        return Err(Error::new(format!("{HTTP_FAILURE}{}", response.status())));
    }
    let body = response.json().await?;
    let models = body["data"]
        .as_array()
        .ok_or_else(|| Error::new(INVALID_LIST))?;
    let ids = models.iter().filter_map(|model| model["id"].as_str());
    Ok(ids.filter(|id| !id.is_empty()).map(String::from).collect())
}

/// Only our own messages are shown; a transport error could quote credentials.
fn lookup_failure(error: &Error) -> String {
    let known = [MISSING_KEY, INVALID_LIST].contains(&error.message.as_str())
        || error.message.starts_with(HTTP_FAILURE);
    let reason = if known {
        &error.message
    } else {
        "network or timeout error"
    };
    format!("Unable to check registered LiteLLM routes: {reason}. Current model is unchanged.")
}

/// The registered routes, or `None` after reporting a failure or when a newer
/// `/model` command superseded this one.
async fn lookup(
    context: &dyn CommandContext,
    env: &Environment,
    epoch: u64,
) -> Option<IndexSet<String>> {
    let host = context.host();
    let result = registered_models(host, env).await;
    if host.model_epoch.get() != epoch {
        return None;
    }
    result
        .map_err(|error| context.add_system_event(&lookup_failure(&error)))
        .ok()
}

async fn run(args: &str, context: &Context) {
    let host = context.host();
    let epoch = host.model_epoch.get() + 1;
    host.model_epoch.set(epoch);
    match args {
        "" => list(context, epoch).await,
        "clear" | "off" | "none" => {
            host.set_model_override("");
            context
                .add_system_event("Model override cleared. Default chain resumes on next message.");
        }
        id => select(id, &**context, epoch).await,
    }
}

async fn select(id: &str, context: &dyn CommandContext, epoch: u64) {
    let env = model_environment(&context.host().env);
    if !configured(&env).values().flatten().any(|known| known == id) {
        context.add_system_event(&format!(
            "Model '{id}' has no configured route for this installation. Use /model to list registered routes."
        ));
        return;
    }
    let Some(registered) = lookup(context, &env, epoch).await else {
        return;
    };
    if !registered.contains(id) {
        context.add_system_event(&format!("Model '{id}' is not registered on the LiteLLM proxy. Use /model to list registered routes. Current model is unchanged."));
        return;
    }
    context.host().set_model_override(id);
    context.add_system_event(&format!(
        "Model override set: {id}\nTakes effect on the next message. Type /model clear to revert."
    ));
}

async fn list(context: &Context, epoch: u64) {
    let current = context.host().model_override();
    let env = model_environment(&context.host().env);
    let Some(registered) = lookup(&**context, &env, epoch).await else {
        return;
    };
    let mut groups = configured(&env);
    groups.retain(|_, ids| {
        ids.retain(|id| registered.contains(id));
        !ids.is_empty()
    });
    let mut options = vec![PickerOption::new("Default credential chain", "clear")];
    options.extend(
        groups
            .values()
            .flatten()
            .map(|id| PickerOption::new(id, id)),
    );
    let selection = context.clone();
    let shown = if current.is_empty() {
        "default"
    } else {
        &current
    };
    let picker = Picker {
        title: format!(
            "Registered LiteLLM routes · provider entitlement unverified (current: {shown})"
        ),
        options,
        on_select: Rc::new(move |value| {
            let context = selection.clone();
            Box::pin(async move {
                run(&value, &context).await;
                Ok(())
            })
        }),
    };
    if !context.open_picker(picker) {
        context.add_system_event(&listing(&current, &groups));
    }
}

fn listing(current: &str, groups: &IndexMap<String, Vec<String>>) -> String {
    let mut lines = vec![if current.is_empty() {
        "No override active — using the credentials-priority chain from .env".into()
    } else {
        format!("Active override: {current}")
    }];
    lines.push(String::new());
    lines.push("Registered LiteLLM routes (provider entitlement is not verified):".into());
    for (group, ids) in groups {
        lines.push(format!("  {group}:"));
        lines.extend(ids.iter().map(|id| format!("    {id}")));
    }
    if groups.is_empty() {
        lines.push("  No locally configured routes are registered on LiteLLM. Check the proxy and local .env.".into());
    }
    lines.push(String::new());
    lines.push("Usage:".into());
    lines.push("  /model <id>     Switch the primary model for the next message".into());
    lines.push("  /model clear    Drop the override, resume the default chain".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_transport_errors() {
        let hidden = lookup_failure(&Error::new("secret-test-key"));
        assert!(hidden.contains("network or timeout error") && !hidden.contains("secret-test-key"));
        assert!(
            lookup_failure(&Error::new("LiteLLM route lookup returned HTTP 503"))
                .contains("HTTP 503")
        );
    }
}
