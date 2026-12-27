//! Compares the model that the user entered for a local endpoint with those that
//! the endpoint serves. A problem keeps the user in the onboarding form, so a
//! selected local provider can answer the first request.

use std::time::Duration;

use super::ollama_models::{TagsReply, tag_names};
use super::probe_urls::candidate_probe_urls;
use crate::internal::platform::go::{Context, Error, Result, fold, quote};
use crate::internal::platform::gojson::{go_struct, unmarshal};
use crate::internal::platform::gourl::GoUrl;
use crate::internal::platform::http::{HttpClient, Request};

#[cfg(test)]
mod tests;

/// Bounds the discovery over all candidate addresses together.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Real answers are tiny; a misconfigured proxy could send an endless page.
pub const MAX_REPLY: usize = 2 << 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalModelResolution {
    /// The model for `.env`.
    pub model: String,
    /// The model is not the one that was entered.
    pub changed: bool,
    pub notice: String,
    /// Blocks the onboarding while it is not empty.
    pub warning: String,
}

struct Provider {
    name: &'static str,
    /// How to get a model served.
    hint: &'static str,
    list_url: fn(&str) -> String,
    parse: fn(&[u8]) -> Result<Vec<String>>,
}

const LM_STUDIO: Provider = Provider {
    name: "LM Studio",
    hint: "start the LM Studio server (Developer tab → Start) and load a model, then continue the wizard",
    list_url: lm_studio_models_url,
    parse: parse_openai_models,
};

const OLLAMA: Provider = Provider {
    name: "Ollama",
    hint: "start Ollama (OLLAMA_HOST=0.0.0.0:11434 ollama serve) and pull a model",
    list_url: ollama_tags_url,
    parse: parse_ollama_tags,
};

/// The client for discovery. The discovery timeout is the real bound.
pub fn probe_client() -> HttpClient {
    HttpClient::new(DISCOVERY_TIMEOUT)
}

pub fn resolve_lmstudio_model(
    client: &HttpClient,
    base: &str,
    entered: &str,
) -> LocalModelResolution {
    resolve(&LM_STUDIO, client, base, entered)
}

/// Only catches a model that does not belong to the entered address. Whether
/// models can call tools is checked when the wizard starts.
pub fn resolve_ollama_model(
    client: &HttpClient,
    base: &str,
    entered: &str,
) -> LocalModelResolution {
    resolve(&OLLAMA, client, base, entered)
}

fn resolve(
    provider: &Provider,
    client: &HttpClient,
    base: &str,
    entered: &str,
) -> LocalModelResolution {
    let served = discover(provider, client, base, DISCOVERY_TIMEOUT);
    reconcile(provider, base, entered, served)
}

/// The list of the first candidate address that answers. The error is the last
/// candidate's: on the host, a refused connection to this machine says more
/// than an unknown `host.docker.internal`.
fn discover(
    provider: &Provider,
    client: &HttpClient,
    base: &str,
    timeout: Duration,
) -> Result<Vec<String>> {
    let ctx = Context::background().with_timeout(timeout);
    let mut result = Ok(Vec::new());
    for candidate in candidate_probe_urls(base.trim()) {
        result = fetch(provider, client, &ctx, &(provider.list_url)(&candidate));
        if result.is_ok() || ctx.err().is_some() {
            break;
        }
    }
    result
}

fn fetch(
    provider: &Provider,
    client: &HttpClient,
    ctx: &Context,
    endpoint: &str,
) -> Result<Vec<String>> {
    let response = client.send(ctx, &Request::get(endpoint), MAX_REPLY)?;
    if response.status >= 400 {
        let status = response.status;
        return Err(Error::new(format!("{endpoint} answered HTTP {status}")));
    }
    (provider.parse)(response.read_all()?)
}

/// The base may or may not end in `/v1` already.
pub fn lm_studio_models_url(base: &str) -> String {
    with_path(base, |path| match path.ends_with("/v1") {
        true => format!("{path}/models"),
        false => format!("{path}/v1/models"),
    })
}

/// Ollama's own API is at the root, but a base that was copied from an
/// OpenAI-compatible setup may end in `/v1`.
fn ollama_tags_url(base: &str) -> String {
    with_path(base, |path| {
        format!("{}/api/tags", path.strip_suffix("/v1").unwrap_or(path))
    })
}

/// Changes the path and drops the query. A base that is no address is extended
/// as text, so that the request reports the problem.
fn with_path(base: &str, change: impl Fn(&str) -> String) -> String {
    let base = base.trim();
    match GoUrl::parse(base) {
        Ok(mut url) if !url.host.is_empty() => {
            let path = String::from_utf8_lossy(&url.path.decoded).into_owned();
            url.path = change(path.trim_end_matches('/')).into();
            url.raw_query.clear();
            url.fragment = String::new().into();
            url.to_string()
        }
        _ => change(base.trim_end_matches('/')),
    }
}

go_struct! {
    struct OpenAiModels = "cmd.openAIModelsResponse" {
        data: Vec<OpenAiModel> = "Data", "data";
    }
}

go_struct! {
    struct OpenAiModel {
        id: String = "ID", "id";
    }
}

pub fn parse_openai_models(body: &[u8]) -> Result<Vec<String>> {
    let reply: OpenAiModels = unmarshal(body).map_err(|err| err.wrap("parse model list"))?;
    let ids = reply.data.iter().map(|model| model.id.trim());
    Ok(ids.filter(|id| !id.is_empty()).map(str::to_owned).collect())
}

fn parse_ollama_tags(body: &[u8]) -> Result<Vec<String>> {
    let reply: TagsReply = unmarshal(body).map_err(|err| err.wrap("parse model list"))?;
    Ok(tag_names(&reply))
}

fn reconcile(
    provider: &Provider,
    base: &str,
    entered: &str,
    served: Result<Vec<String>>,
) -> LocalModelResolution {
    let entered = entered.trim();
    let shown = quote(entered);
    let Provider { name, hint, .. } = provider;
    let kept = |warning: String| LocalModelResolution {
        model: entered.to_owned(),
        warning,
        ..LocalModelResolution::default()
    };
    let changed = |model: &String, notice: String| LocalModelResolution {
        model: model.clone(),
        changed: true,
        notice,
        ..LocalModelResolution::default()
    };
    let models = match served {
        Ok(models) => models,
        Err(err) => {
            return kept(format!(
                "could not reach {name} at {base} ({err}) — keeping model {shown}. Before continuing, {hint}."
            ));
        }
    };
    if models.iter().any(|model| model == entered) {
        return kept(String::new());
    }
    if let Some(model) = models.iter().find(|model| fold(model) == fold(entered)) {
        let exact = quote(model);
        return changed(
            model,
            format!("{name} serves {exact} (entered {shown}) — using the server's exact model id."),
        );
    }
    match models.as_slice() {
        [] => kept(format!(
            "{name} is reachable at {base} but has no model loaded — keeping model {shown}. Load/pull a model, then continue ({hint})."
        )),
        [model] => changed(
            model,
            format!(
                "model {shown} is not loaded in {name}; auto-selected the only loaded model {}.",
                quote(model)
            ),
        ),
        models => kept(format!(
            "model {shown} is not among the models {name} serves at {base} ({}) — keeping {shown}. Load that model, or go back and enter one of the served ids.",
            summarize_models(models)
        )),
    }
}

/// The first models only, because a library can be long.
pub fn summarize_models(models: &[String]) -> String {
    const SHOWN: usize = 8;
    if models.len() <= SHOWN {
        return models.join(", ");
    }
    let rest = models.len() - SHOWN;
    format!("{}, … and {rest} more", models[..SHOWN].join(", "))
}
