//! Whether Ollama answers, and whether its models can call tools.
//!
//! Agents always send tool calls, so a model without them fails later in ways
//! that are hard to read. The checks only print lines; they never stop the proxy.

use std::collections::BTreeSet;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};

use super::{Env, variable};
use crate::httpx::Response;
use crate::python_json::{dumps_ascii, loads_bytes};
use crate::python_object::error_text;
use crate::python_tool::strip;
use crate::python_url::SplitUrl;
use crate::python_urllib::{Call, failure, open};
use crate::python_value::{no_attribute, python_repr, python_repr_str};

const LOCAL: [&str; 2] = ["ollama_chat", "ollama"];
const CLOUD: [&str; 1] = ["ollama_cloud"];
const CLOUD_BASE: &str = "https://ollama.com";
const DNS_SIGNALS: [&str; 5] = [
    "name or service not known",
    "name resolution",
    "nodename nor servname",
    "temporary failure in name resolution",
    "no address associated",
];

/// The models of the given providers, without the provider.
fn models<'a>(requested: &'a BTreeSet<String>, providers: &[&str]) -> Vec<&'a str> {
    requested
        .iter()
        .filter_map(|model| model.split_once('/'))
        .filter(|(provider, tag)| {
            providers.contains(&provider.to_lowercase().as_str()) && !tag.is_empty()
        })
        .map(|(_, tag)| tag)
        .collect()
}

/// The root of the native API, for a base that may end in `/v1`.
fn native_base(base: &str) -> &str {
    let base = strip(base).trim_end_matches('/');
    match base.strip_suffix("/v1").unwrap_or(base) {
        "" => CLOUD_BASE,
        base => base,
    }
}

struct Probe<'a> {
    base: &'a str,
    key: Option<&'a str>,
    env: &'a Env,
    in_wsl: bool,
}

impl Probe<'_> {
    async fn send(&self, path: &str, body: Option<String>, seconds: u64) -> Result<Response, Fail> {
        let url = format!("{}{path}", self.base.trim_end_matches('/'));
        let call = Call {
            url: &url,
            key: self.key,
            body,
            seconds,
        };
        open(self.env, call).await
    }

    fn auth_error(&self, status: u16) -> String {
        format!(
            "Ollama Cloud at {} rejected the request (HTTP {status}). \
             The API key is missing or invalid — set OLLAMA_CLOUD_API_KEY \
             (or OLLAMA_API_KEY) to a valid key from \
             https://ollama.com/settings/keys. Until then every agent turn \
             401s and the Soundwave interview can't hand off.",
            self.base
        )
    }

    fn transport_error(&self, error: &Fail) -> String {
        let base = self.base;
        let reason = error_text(error);
        let lower = reason.to_lowercase();
        let hint = |hint: &'static str| if self.in_wsl { hint } else { "" };
        if lower.contains("refused") {
            format!(
                "Cannot reach {base}: connection refused. Ollama is most \
                 likely bound to 127.0.0.1 only — relaunch with \
                 OLLAMA_HOST=0.0.0.0:11434 ollama serve so the litellm \
                 container can reach it.{}",
                hint(WSL_REFUSED)
            )
        } else if DNS_SIGNALS.iter().any(|signal| lower.contains(signal)) {
            format!(
                "Cannot resolve host for {base}. The litellm service in \
                 docker-compose.yml needs \
                 extra_hosts: ['host.docker.internal:host-gateway'] for the \
                 default URL to resolve.{}",
                hint(WSL_DNS)
            )
        } else if lower.contains("timed out") || error.kind().ends_with("Timeout") {
            format!(
                "Cannot reach {base}: request timed out. The host is \
                 resolvable but not answering on port 11434 within the \
                 probe window.{}",
                hint(WSL_TIMEOUT)
            )
        } else {
            format!("Cannot reach {base}: {}", failure(error))
        }
    }

    /// The line that says why Ollama cannot be used, if it cannot.
    async fn unreachable(&self) -> Result<Option<String>, Fail> {
        let base = self.base;
        if strip(base).is_empty() {
            return Ok(Some("OLLAMA_API_BASE is empty.".into()));
        }
        let host = SplitUrl::parse(base)?.hostname();
        if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            return Ok(Some(format!(
                "OLLAMA_API_BASE={base} points at the container's own \
                 loopback. From inside Docker localhost is the container, \
                 never the host. Use http://host.docker.internal:11434 — \
                 compose's extra_hosts mapping resolves that to the host."
            )));
        }
        Ok(match self.send("/api/tags", None, 2).await {
            Err(error) => Some(self.transport_error(&error)),
            Ok(reply) => match reply.status {
                200..=299 => None,
                status @ (401 | 403) => Some(self.auth_error(status)),
                status => Some(format!(
                    "Ollama responded with HTTP {status} at {base}: {}",
                    reply.reason
                )),
            },
        })
    }

    /// The line to print about `model`, if any.
    async fn tools(&self, model: &str) -> Result<Option<String>, Fail> {
        if strip(model).is_empty() {
            let line = "Missing OLLAMA_API_BASE or model name for capability probe.";
            return Ok(Some(line.into()));
        }
        let body = dumps_ascii(&json!({"name": model}));
        let reply = match self.send("/api/show", Some(body), 5).await {
            Ok(reply) => reply,
            Err(error) => return Ok(Some(self.transport_error(&error))),
        };
        let name = python_repr_str(model);
        match reply.status {
            200..=299 => self.capabilities(&name, &reply.content),
            404 => Ok(Some(format!(
                "Ollama model {name} is not pulled on this host. Run: ollama pull {model}"
            ))),
            status @ (401 | 403) => Ok(Some(self.auth_error(status))),
            status => Ok(Some(format!(
                "Ollama /api/show returned HTTP {status} for {name}: {}",
                reply.reason
            ))),
        }
    }

    fn capabilities(&self, name: &str, body: &[u8]) -> Result<Option<String>, Fail> {
        let data = match loads_bytes(body) {
            Ok(data) => data,
            Err(error) if error.is_decode_error() => {
                let line = format!("Ollama /api/show returned non-JSON body for {name}.");
                return Ok(Some(line));
            }
            Err(error) => return Err(error.into()),
        };
        let fields = data.as_object().ok_or_else(|| no_attribute(&data, "get"))?;
        let Some(Value::Array(found)) = fields.get("capabilities") else {
            return Ok(Some(format!(
                "Ollama at {} did not report capabilities for \
                 {name} (Ollama < 0.3?). Tool calling may still work; \
                 if requests fail, upgrade Ollama and re-pull the model.",
                self.base
            )));
        };
        if found.iter().any(|capability| capability == "tools") {
            return Ok(None);
        }
        Ok(Some(format!(
            "Model {name} does not advertise the 'tools' capability \
             (reported: {}). Decepticon agents always emit \
             tool calls — pull a tool-capable model instead \
             (e.g. qwen3-coder, llama3.3, mistral-small3) and set \
             OLLAMA_MODEL accordingly.",
            python_repr(&Value::Array(found.clone()))
        )))
    }

    /// Prints the lines about Ollama and each model.
    async fn run(
        &self,
        models: &[&str],
        prefix: &str,
        print: &mut impl FnMut(String),
    ) -> Result<(), Fail> {
        // Python collects the lines first, so an unexpected error drops them.
        let mut lines = Vec::new();
        if let Some(line) = self.unreachable().await? {
            lines.push(line);
        } else {
            for model in models {
                lines.extend(self.tools(model).await?);
            }
        }
        lines
            .iter()
            .for_each(|line| print(format!("{prefix} {line}")));
        Ok(())
    }
}

/// Checks the local and the cloud Ollama, when models of theirs are requested.
pub(super) async fn check(
    requested: &BTreeSet<String>,
    env: &Env,
    in_wsl: bool,
    mut print: impl FnMut(String),
) {
    if let Err(error) = check_both(requested, env, in_wsl, &mut print).await {
        let error = error_text(&error);
        print(format!(
            "[decepticon ollama] probe failed unexpectedly: {error}"
        ));
    }
}

async fn check_both(
    requested: &BTreeSet<String>,
    env: &Env,
    in_wsl: bool,
    print: &mut impl FnMut(String),
) -> Result<(), Fail> {
    let local = models(requested, &LOCAL);
    if !local.is_empty() {
        let probe = Probe {
            base: strip(variable(env, "OLLAMA_API_BASE")),
            key: None,
            env,
            in_wsl,
        };
        probe.run(&local, "[decepticon ollama]", print).await?;
    }
    let cloud = models(requested, &CLOUD);
    if cloud.is_empty() {
        return Ok(());
    }
    let prefix = "[decepticon ollama-cloud]";
    let keys = ["OLLAMA_CLOUD_API_KEY", "OLLAMA_API_KEY"];
    let mut keys = keys.iter().map(|name| strip(variable(env, name)));
    let Some(key) = keys.find(|key| !key.is_empty()) else {
        print(format!(
            "{prefix} Ollama Cloud is selected but no API key is set. `decepticon \
             onboard` writes OLLAMA_CLOUD_API_KEY — set it (or \
             OLLAMA_API_KEY) to a key from \
             https://ollama.com/settings/keys, otherwise every request \
             401s and the Soundwave interview can't hand off to Decepticon."
        ));
        return Ok(());
    };
    let probe = Probe {
        base: native_base(variable(env, "OLLAMA_CLOUD_API_BASE")),
        key: Some(key),
        env,
        in_wsl,
    };
    probe.run(&cloud, prefix, print).await
}

const WSL_REFUSED: &str = " (WSL2 detected) On WSL2 the most common cause is \
    Ollama bound only to the WSL2 loopback. Verify with \
    `netstat -tlnp | grep 11434` on the WSL host — if the \
    Local Address shows 127.0.0.1:11434, that's the bug. \
    Restart Ollama with `OLLAMA_HOST=0.0.0.0:11434 ollama \
    serve` (or set `OLLAMA_HOST=0.0.0.0` in the ollama \
    systemd unit / launchd plist) so it binds to all \
    interfaces.";
const WSL_DNS: &str = " (WSL2 detected) Docker Desktop registers \
    host.docker.internal automatically — if you're using \
    native Docker inside WSL (no Docker Desktop), make \
    sure `docker-compose.yml`'s litellm service still \
    has `extra_hosts: ['host.docker.internal:host-gateway']` \
    (it does by default; check you're not running a stale \
    compose override). As a workaround, set \
    OLLAMA_API_BASE to your WSL distro's IP \
    (`ip -4 addr show eth0 | grep inet | awk '{print $2}' \
    | cut -d/ -f1`) — but prefer fixing the bridge resolution.";
const WSL_TIMEOUT: &str = " (WSL2 detected) WSL2's bridged networking can drop \
    host-bound traffic when Windows Defender Firewall is \
    blocking the inbound port. On Windows admin PowerShell: \
    `New-NetFirewallRule -DisplayName 'Ollama for WSL2' \
    -Direction Inbound -LocalPort 11434 -Protocol TCP \
    -Action Allow`. If you're on WSL2 mirrored networking \
    (Win11 22H2+), confirm `[wsl2] networkingMode=mirrored` \
    in `%USERPROFILE%/.wslconfig` and restart with \
    `wsl --shutdown`.";
