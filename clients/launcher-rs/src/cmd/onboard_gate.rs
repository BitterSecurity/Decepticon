//! Decides whether the answers of the setup wizard can work. Otherwise a key
//! from a template or a server without a model would only fail with the first
//! request to the model.

use super::local_models::{
    DISCOVERY_TIMEOUT, LocalModelResolution, MAX_REPLY, lm_studio_models_url, parse_openai_models,
    probe_client, summarize_models,
};
use super::ollama_models::OllamaProbe;
use super::onboard::methods::{CUSTOM_OPENAI_API, LMSTUDIO_LOCAL, OLLAMA_CLOUD, OLLAMA_LOCAL};
use super::probe_urls::candidate_probe_urls;
use crate::internal::config::{Env, profile_coverage_problem, provider_problem, usable_providers};
use crate::internal::platform::go::{Context, Error, quote};
use crate::internal::platform::http::Request;

#[cfg(test)]
mod tests;

/// What the model list of an OpenAI-compatible endpoint answered.
#[derive(Debug, Clone, PartialEq)]
pub enum EndpointProbe {
    /// The models are empty unless the status is 200.
    Answered { status: u16, models: Vec<String> },
    /// With the last error, if there was an address to try.
    Unreachable(Option<Error>),
}

/// Asks the candidate addresses with the entered key. The first answer counts,
/// whatever it is.
pub fn probe_openai_endpoint(base: &str, key: &str) -> EndpointProbe {
    let client = probe_client();
    let ctx = Context::background().with_timeout(DISCOVERY_TIMEOUT);
    let mut last = None;
    for candidate in candidate_probe_urls(base.trim()) {
        let mut request = Request::get(lm_studio_models_url(&candidate));
        if !key.trim().is_empty() {
            request = request.header("Authorization", &format!("Bearer {}", key.trim()));
        }
        match client.send(&ctx, &request, MAX_REPLY) {
            Ok(response) => {
                // A list that cannot be read is no list to compare with.
                let models = Some(response.status)
                    .filter(|status| *status == 200)
                    .and_then(|_| parse_openai_models(&response.body).ok())
                    .unwrap_or_default();
                return EndpointProbe::Answered {
                    status: response.status,
                    models,
                };
            }
            Err(failure) => last = Some(failure.into()),
        }
        if ctx.err().is_some() {
            break;
        }
    }
    EndpointProbe::Unreachable(last)
}

/// The answers, and what the probes of the selected methods found.
pub struct GateInput<'a> {
    pub methods: &'a [&'a str],
    /// The settings as they would be written.
    pub env: &'a Env,
    /// Where the credential files are. Empty is the user's home directory.
    pub home_dir: &'a str,
    pub lm_studio: Option<&'a LocalModelResolution>,
    pub ollama_probe: Option<&'a OllamaProbe>,
    pub ollama: Option<&'a LocalModelResolution>,
    pub custom: Option<&'a EndpointProbe>,
    pub ollama_cloud: Option<&'a EndpointProbe>,
}

#[derive(Debug, Default)]
pub struct Verdict {
    /// The user has to change an answer or start a server.
    pub problems: Vec<String>,
    /// Shown once the wizard is complete.
    pub warnings: Vec<String>,
}

/// One method has to work, and a selected local server has to serve a model
/// even if another method works: the user can start it without leaving the
/// wizard. Other methods that do not work yet only cause a warning, because
/// their login may follow later.
pub fn evaluate(input: &GateInput<'_>) -> Verdict {
    let mut verdict = Verdict::default();
    let usable = usable_providers(input.env, input.home_dir);
    let is_usable = |method: &str| usable.iter().any(|name| name == method);
    let reason =
        |method: &str| provider_problem(input.env, input.home_dir, method).unwrap_or_default();
    let any_usable = input.methods.iter().any(|method| is_usable(method));
    if !any_usable {
        verdict.problems.push("no usable model provider is configured yet — onboarding needs at least one working method:".to_owned());
        let reasons = input.methods.iter();
        let reasons = reasons.map(|method| format!("  {method}: {}", reason(method)));
        verdict.problems.extend(reasons);
    }
    verdict.problems.extend(local_problems(input));
    for endpoint in &ENDPOINTS {
        endpoint.judge(input, &mut verdict);
    }
    if !any_usable {
        return verdict;
    }
    for method in input.methods {
        if is_usable(method) || matches!(*method, LMSTUDIO_LOCAL | OLLAMA_LOCAL) {
            continue;
        }
        verdict.warnings.push(format!(
            "{method} is selected but not usable yet ({}) — it stays enabled in .env; complete it later or re-run 'decepticon onboard --reset'.",
            reason(method)
        ));
    }
    let uncovered = profile_coverage_problem(input.env, input.home_dir);
    verdict.problems.extend(uncovered);
    verdict
}

fn local_problems(input: &GateInput<'_>) -> Vec<String> {
    let warning = |resolution: Option<&LocalModelResolution>| {
        resolution
            .map(|resolution| resolution.warning.clone())
            .filter(|warning| !warning.is_empty())
    };
    let mut problems = Vec::new();
    if input.methods.contains(&LMSTUDIO_LOCAL) {
        problems.extend(warning(input.lm_studio));
    }
    if input.methods.contains(&OLLAMA_LOCAL) {
        let unusable = input
            .ollama_probe
            .filter(|probe| probe.tool_capable_models.is_empty());
        problems.extend(match unusable {
            Some(probe) => {
                let base = input.env.get("OLLAMA_API_BASE").map_or("", String::as_str);
                Some(ollama_unusable(probe, base))
            }
            None => warning(input.ollama),
        });
    }
    problems
}

/// The same advice as in the form, which the user may have skipped.
fn ollama_unusable(probe: &OllamaProbe, base_url: &str) -> String {
    const PULL: &str = "  ollama pull qwen3-coder:30b\n  ollama show qwen3-coder:30b   # capabilities should list 'tools'";
    if probe.reachable {
        return format!(
            "Ollama selected but no tool-capable models found on the host.\n\
             Decepticon agents always emit tool calls — pull a tool-capable\n\
             model and verify it advertises tools:\n\n{PULL}"
        );
    }
    format!(
        "Ollama selected but the host probe could not reach {base_url}.\n\
         Make sure Ollama is running and bound to all interfaces (the\n\
         default 127.0.0.1 binding is invisible to containers), then\n\
         pull a tool-capable model and re-run:\n\n  OLLAMA_HOST=0.0.0.0:11434 ollama serve\n{PULL}\n  decepticon onboard --reset"
    )
}

/// A method whose endpoint the user entered.
struct Endpoint {
    method: &'static str,
    key: &'static str,
    model: &'static str,
    probe: for<'a> fn(&GateInput<'a>) -> Option<&'a EndpointProbe>,
}

const ENDPOINTS: [Endpoint; 2] = [
    Endpoint {
        method: CUSTOM_OPENAI_API,
        key: "CUSTOM_OPENAI_API_KEY",
        model: "CUSTOM_OPENAI_MODEL",
        probe: |input| input.custom,
    },
    Endpoint {
        method: OLLAMA_CLOUD,
        key: "OLLAMA_CLOUD_API_KEY",
        model: "OLLAMA_CLOUD_MODEL",
        probe: |input| input.ollama_cloud,
    },
];

impl Endpoint {
    /// Only a rejected key is certainly wrong. The containers may reach an
    /// endpoint that the host does not, and gateways serve models that they do
    /// not list.
    fn judge(&self, input: &GateInput<'_>, verdict: &mut Verdict) {
        let Self {
            method, key, model, ..
        } = self;
        let Some(probe) = (self.probe)(input).filter(|_| input.methods.contains(method)) else {
            return;
        };
        let entered = input.env.get(*model).map_or("", |name| name.trim());
        let warning = match probe {
            EndpointProbe::Answered {
                status: status @ (401 | 403),
                ..
            } => {
                verdict.problems.push(format!(
                    "the {method} endpoint answered HTTP {status} — it rejected the entered {key}. Check the key (and that it belongs to this endpoint), then continue."
                ));
                return;
            }
            EndpointProbe::Unreachable(err) => format!(
                "could not reach the {method} endpoint from this host ({}) — keeping the configuration, since the endpoint may only be reachable from inside the Decepticon containers (container network / VPN). Verify it answers before the first run.",
                err.as_ref().map_or("<nil>".to_owned(), Error::to_string)
            ),
            EndpointProbe::Answered { status, .. } if *status != 200 => format!(
                "the {method} endpoint answered HTTP {status} on /models — keeping the configuration; some gateways do not implement /models. Verify the base URL and {model} before the first run."
            ),
            EndpointProbe::Answered { models, .. }
                if !models.is_empty() && !models.iter().any(|name| name == entered) =>
            {
                format!(
                    "{model} {} is not in the endpoint's model list ({}) — keeping it, since gateways often serve unlisted aliases. Double-check the model id if the first call fails.",
                    quote(entered),
                    summarize_models(models)
                )
            }
            EndpointProbe::Answered { .. } => return,
        };
        verdict.warnings.push(warning);
    }
}
