//! Finds the models of a host's Ollama that can call tools, for the start of
//! the onboarding wizard.

use std::time::Duration;

use super::local_models::MAX_REPLY;
use super::probe_urls::candidate_probe_urls;
use crate::internal::platform::go::Context;
use crate::internal::platform::gojson::{go_struct, marshal, unmarshal};
use crate::internal::platform::http::{HttpClient, Request};

#[cfg(test)]
mod tests;

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OllamaProbe {
    /// Ollama answered, even if it has no usable model.
    pub reachable: bool,
    pub tool_capable_models: Vec<String>,
}

go_struct! {
    pub struct TagsReply = "cmd.ollamaTagsResponse" {
        models: Vec<Tag> = "Models", "models";
    }
}

go_struct! {
    struct Tag = "cmd.ollamaTag" {
        name: String = "Name", "name";
    }
}

go_struct! {
    struct ShowReply = "cmd.ollamaShowResponse" {
        capabilities: Vec<String> = "Capabilities", "capabilities";
    }
}

pub fn tag_names(reply: &TagsReply) -> Vec<String> {
    let names = reply.models.iter().map(|tag| tag.name.trim());
    names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn probe_ollama_for_onboard(base: &str) -> OllamaProbe {
    probe(&HttpClient::new(PROBE_TIMEOUT), base)
}

/// Asks the first candidate address that lists its models.
fn probe(client: &HttpClient, base: &str) -> OllamaProbe {
    for candidate in candidate_probe_urls(base) {
        let base = candidate.trim_end_matches('/');
        let request = Request::get(format!("{base}/api/tags"));
        if let Some(tags) = answer(client, &request) {
            return OllamaProbe {
                reachable: true,
                tool_capable_models: tool_capable(client, base, tag_names(&tags)),
            };
        }
    }
    OllamaProbe::default()
}

/// A decoded answer. Why there is none makes no difference to the wizard.
fn answer<T: crate::internal::platform::gojson::GoValue>(
    client: &HttpClient,
    request: &Request,
) -> Option<T> {
    let response = client
        .send(&Context::background(), request, MAX_REPLY)
        .ok()?;
    if response.status >= 400 {
        return None;
    }
    unmarshal(response.read_all().ok()?).ok()
}

/// Asks about all models at the same time, so that a large library fits into
/// the time that the wizard waits.
fn tool_capable(client: &HttpClient, base: &str, mut models: Vec<String>) -> Vec<String> {
    let capable: Vec<bool> = std::thread::scope(|scope| {
        let mut asked = Vec::new();
        for model in &models {
            asked.push(scope.spawn(move || has_tools(client, base, model)));
        }
        let answers = asked.into_iter().map(|thread| thread.join());
        answers.map(|answer| answer.unwrap_or(false)).collect()
    });
    let mut capable = capable.into_iter();
    models.retain(|_| capable.next().unwrap_or(false));
    models
}

/// Ollama before 0.3 does not report capabilities; its models do not count.
fn has_tools(client: &HttpClient, base: &str, model: &str) -> bool {
    let Ok(name) = marshal(&model) else {
        return false;
    };
    let request = Request::post(format!("{base}/api/show"), format!("{{\"name\":{name}}}"))
        .header("Content-Type", "application/json");
    let reply: Option<ShowReply> = answer(client, &request);
    reply.is_some_and(|reply| reply.capabilities.iter().any(|name| name == "tools"))
}
