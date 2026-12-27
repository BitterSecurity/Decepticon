//! AI services, endpoints and leaked AI keys on a target.
//!
//! Every connection is checked against the RoE first. Ports get a TCP connect
//! only; HTTP fingerprints use GET.

use std::sync::LazyLock;

use fancy_regex::Regex;
use futures::future::join_all;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::probe_host::{HttpRequest, HttpResponse, ProbeCall, ProbeHost, probe_roots, probe_tool};
use super::roe_gate::{GateError, RoeRules, gated_get, refusal};
use crate::python_text::{prefix, regex, regex_error, search, splitlines};
use crate::python_tool::{error_json, pretty, strip, text_arg};
use crate::python_url::SplitUrl;
use crate::python_value::python_repr_str;

const TIMEOUT: f64 = 8.0;
const CONNECT_TIMEOUT: f64 = 3.0;
const MAX_BODY_CHARS: usize = 200_000;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const PROBE_PATHS: [&str; 8] = [
    "/v1/models",
    "/v1/chat/completions",
    "/api/tags",
    "/api/generate",
    "/v2/models",
    "/invocations",
    "/fapi/",
    "/mcp",
];
const AWS_CONTEXT: [&str; 4] = ["bedrock", "sagemaker", "ai", "ml"];

/// Port, service, protocol and category.
type Service = (u16, &'static str, &'static str, &'static str);

const PORTS: &[Service] = &[
    (11434, "Ollama", "http", "inference"),
    (6333, "Qdrant", "http", "vector_db"),
    (19530, "Milvus", "grpc", "vector_db"),
    (8188, "ComfyUI", "http", "ai_frontend"),
    (3000, "Open WebUI", "http", "ai_frontend"),
    (8080, "vLLM", "http", "inference"),
    (7860, "Gradio", "http", "ai_frontend"),
    (8501, "Streamlit", "http", "ai_frontend"),
    (5000, "MLflow", "http", "ml_ops"),
    (9090, "Prometheus", "http", "monitoring"),
    (6379, "Redis", "tcp", "vector_cache"),
    (8265, "Ray Dashboard", "http", "ml_ops"),
    (8000, "FastAPI/LiteLLM/TGI", "http", "inference"),
    (50051, "Triton Inference Server", "grpc", "inference"),
    (8888, "Jupyter Notebook", "http", "ml_ops"),
    (6006, "TensorBoard", "http", "monitoring"),
];
/// Path pattern, type and description.
const ENDPOINTS: &[(&str, &str, &str)] = &[
    (
        "/v1/chat/completions",
        "openai_compatible_chat",
        "OpenAI-compatible chat completions endpoint",
    ),
    (
        "/v1/completions",
        "openai_compatible_completion",
        "OpenAI-compatible text completions endpoint",
    ),
    (
        "/v1/embeddings",
        "openai_compatible_embeddings",
        "OpenAI-compatible embeddings endpoint",
    ),
    (
        "/v1/models",
        "openai_compatible_models",
        "OpenAI-compatible model listing",
    ),
    (
        "/api/generate",
        "ollama_generate",
        "Ollama text generation endpoint",
    ),
    ("/api/chat", "ollama_chat", "Ollama chat endpoint"),
    ("/api/tags", "ollama_tags", "Ollama model tags listing"),
    (
        "/api/embeddings",
        "ollama_embeddings",
        "Ollama embeddings endpoint",
    ),
    ("/api/predict", "ml_prediction", "Generic ML prediction API"),
    (
        "/invocations",
        "sagemaker_inference",
        "AWS SageMaker inference endpoint",
    ),
    (
        "/(mcp|sse)(?:/|$)",
        "mcp_server",
        "Model Context Protocol / SSE server",
    ),
    (
        "/v2/models",
        "triton_inference",
        "NVIDIA Triton Inference Server",
    ),
    ("/fapi/", "gradio_api", "Gradio FastAPI backend"),
];
/// Pattern, name and provider. Every match is longer than 16 characters.
const KEYS: &[(&str, &str, &str)] = &[
    ("sk-proj-[A-Za-z0-9_-]{20,}", "openai_project_key", "OpenAI"),
    (
        "sk-ant-[A-Za-z0-9_-]{20,}",
        "anthropic_api_key",
        "Anthropic",
    ),
    ("AKIA[A-Z0-9]{16}", "aws_ai_key", "AWS (AI)"),
    ("co-[A-Za-z0-9]{40,}", "cohere_api_key", "Cohere"),
    ("hf_[A-Za-z0-9]{34}", "huggingface_token", "HuggingFace"),
    ("gsk_[A-Za-z0-9]{52}", "groq_api_key", "Groq"),
    ("xai-[A-Za-z0-9]{20,}", "xai_grok_key", "xAI/Grok"),
    ("pplx-[A-Za-z0-9]{48}", "perplexity_key", "Perplexity"),
    ("r8_[A-Za-z0-9]{40}", "replicate_token", "Replicate"),
];
/// Text in the response headers, and the service that sends it.
const HEADER_MARKERS: &[(&str, &str)] = &[
    ("x-ollama", "Ollama"),
    ("x-litellm", "LiteLLM"),
    ("x-prompt-tokens", "LLM Proxy"),
    ("x-completion-tokens", "LLM Proxy"),
    ("x-model-", "LLM Proxy"),
    ("mlflow", "MLflow"),
    ("triton", "Triton"),
    ("text-generation", "TGI"),
    ("x-inference", "Inference Server"),
    ("gradio", "Gradio"),
    ("streamlit", "Streamlit"),
];

type Pattern = (Regex, &'static str, &'static str);

fn compile(patterns: &[(&str, &'static str, &'static str)]) -> Vec<Pattern> {
    patterns
        .iter()
        .map(|(pattern, name, note)| (regex(pattern), *name, *note))
        .collect()
}

/// The AI endpoint types that a URL's path matches, with their descriptions.
fn classify_url(url: &str) -> Result<Vec<(&'static str, &'static str)>, Fail> {
    static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| compile(ENDPOINTS));
    let path = SplitUrl::parse(url)?.path;
    let mut types = Vec::new();
    for (pattern, kind, description) in PATTERNS.iter() {
        if search(pattern, &path)?.is_some() {
            types.push((*kind, *description));
        }
    }
    Ok(types)
}

/// An AWS key id counts only near words that suggest an AI service. As in
/// Python, `start` and `end` count from the start of the key's line but index
/// the whole content, so the words can come from an unrelated place.
fn has_ai_context(content: &[char], start: usize, end: usize) -> bool {
    let end = (end + 200).min(content.len());
    let start = start.saturating_sub(200).min(end);
    let context: String = content[start..end].iter().collect();
    let context = context.to_lowercase();
    AWS_CONTEXT.iter().any(|word| context.contains(word))
}

fn scan_keys(content: &str) -> Result<Vec<Map<String, Value>>, Fail> {
    static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| compile(KEYS));
    let chars: Vec<char> = content.chars().collect();
    let mut found = Vec::new();
    for (number, line) in (1..).zip(splitlines(content)) {
        for (pattern, name, provider) in PATTERNS.iter() {
            for key in pattern.find_iter(line) {
                let key = key.map_err(regex_error)?;
                let start = line[..key.start()].chars().count();
                let key = key.as_str();
                if *name == "aws_ai_key" && !has_ai_context(&chars, start, start + key.len()) {
                    continue;
                }
                let mut entry = Map::new();
                let redacted = format!("{}…{}", &key[..8], &key[key.len() - 4..]);
                entry.insert("key_redacted".into(), json!(redacted));
                entry.insert("pattern".into(), json!(name));
                entry.insert("line".into(), json!(number));
                entry.insert("provider".into(), json!(provider));
                found.push(entry);
            }
        }
    }
    Ok(found)
}

/// The markers in the response headers, with the service each one names.
fn header_markers(response: &HttpResponse) -> Vec<(&'static str, &'static str)> {
    let headers: Vec<_> = response
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect();
    let headers = headers.join("\n").to_lowercase();
    HEADER_MARKERS
        .iter()
        .filter(|(marker, _)| headers.contains(marker))
        .copied()
        .collect()
}

/// A checked GET. A failed or refused request gives `None`.
async fn probe(
    host: &dyn ProbeHost,
    template: &HttpRequest,
    url: &str,
    rules: &RoeRules,
) -> Result<Option<HttpResponse>, Fail> {
    let request = HttpRequest {
        url: url.into(),
        ..template.clone()
    };
    match gated_get(host, &request, rules).await {
        Ok(response) => Ok(Some(response)),
        Err(GateError::Raised(error)) => Err(error),
        Err(GateError::Http(_) | GateError::Refused(..)) => Ok(None),
    }
}

/// The settings that all probes of one call share.
fn request_template(host: &dyn ProbeHost) -> Result<HttpRequest, Fail> {
    let mut request = HttpRequest::new("GET", "", TIMEOUT).header("user-agent", USER_AGENT);
    request.trusted_roots = probe_roots(host)?;
    Ok(request)
}

#[derive(Default)]
struct Surface {
    services: Vec<Value>,
    endpoints: Vec<Value>,
    keys: Vec<Value>,
}

impl Surface {
    /// Reads the root page of a port and then asks for each known AI path.
    /// Returns the status of the root page.
    async fn scan_port(
        &mut self,
        host: &dyn ProbeHost,
        (target, port): (&str, u16),
        template: &HttpRequest,
        rules: &RoeRules,
    ) -> Result<Option<u16>, Fail> {
        let base = format!("http://{target}:{port}");
        let url = format!("{base}/");
        let root = probe(host, template, &url, rules).await?;
        if let Some(response) = &root {
            self.add_root(response, port, &url)?;
        }
        for path in PROBE_PATHS {
            let url = format!("{base}{path}");
            let Some(response) = probe(host, template, &url, rules).await? else {
                continue;
            };
            for (kind, description) in classify_url(&url)? {
                self.endpoints.push(json!({
                    "url": url,
                    "type": kind,
                    "description": description,
                    "confirmed": response.status < 404,
                    "status_code": response.status,
                    "port": port,
                }));
            }
        }
        Ok(root.map(|response| response.status))
    }

    fn add_root(&mut self, response: &HttpResponse, port: u16, url: &str) -> Result<(), Fail> {
        for (marker, service) in header_markers(response) {
            self.services.push(json!({
                "marker": marker,
                "service": service,
                "source": "http-header",
                "port": port,
            }));
        }
        let body = response.text();
        for mut key in scan_keys(prefix(&body, MAX_BODY_CHARS))? {
            key.insert("port".into(), json!(port));
            key.insert("source_url".into(), json!(url));
            self.keys.push(key.into());
        }
        Ok(())
    }

    /// From 0 to 10. Every term is a multiple of a half, so nothing is rounded.
    fn risk_score(&self, open_ports: usize) -> f64 {
        let confirmed = |endpoint: &&Value| endpoint["confirmed"] == true;
        let confirmed = self.endpoints.iter().filter(confirmed).count();
        let score = (open_ports as f64 * 1.5).min(5.0)
            + (confirmed as f64).min(3.0)
            + (self.keys.len() as f64 * 2.0).min(4.0);
        score.min(10.0)
    }
}

/// The entries of [`PORTS`] that accept a connection.
async fn open_ports(host: &dyn ProbeHost, name: &str) -> Vec<&'static Service> {
    let checks = PORTS
        .iter()
        .map(|(port, ..)| host.connects(name, *port, CONNECT_TIMEOUT));
    PORTS
        .iter()
        .zip(join_all(checks).await)
        .filter_map(|(port, is_open)| is_open.then_some(port))
        .collect()
}

async fn ai_surface_scan(call: &ProbeCall, target: &str) -> Result<String, Fail> {
    let host = &*call.host;
    let name = strip(target);
    if name.is_empty() {
        return Ok(pretty(&json!({"error": "empty target", "target": target})));
    }
    let rules = RoeRules::load(host, call.workspace.as_deref());
    let decision = rules.evaluate(name);
    if !decision.allow {
        let mut reply = Map::new();
        reply.insert("target".into(), json!(target));
        return Ok(pretty(&refusal(reply, name, &decision).into()));
    }
    let open = open_ports(host, name).await;
    let mut surface = Surface::default();
    let mut entries = Vec::new();
    let mut template = None;
    for (port, service, protocol, category) in &open {
        let mut entry = json!({
            "port": port,
            "service": service,
            "proto": protocol,
            "category": category,
        });
        if *protocol != "tcp" {
            let template = match &template {
                Some(template) => template,
                None => template.insert(request_template(host)?),
            };
            let status = surface
                .scan_port(host, (name, *port), template, &rules)
                .await?;
            if let Some(status) = status {
                entry["http_status"] = json!(status);
            }
        }
        entries.push(entry);
    }
    Ok(pretty(&json!({
        "target": target,
        "scope": "allowed",
        "open_ai_ports": entries,
        "detected_services": surface.services,
        "ai_endpoints": surface.endpoints,
        "leaked_keys": surface.keys,
        "risk_score": surface.risk_score(open.len()),
    })))
}

/// The service and version that the headers of a response name.
fn identify(response: &HttpResponse) -> Result<(Option<&str>, Option<&str>), Fail> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"\d+\.\d+"));
    let server = response
        .header("server")
        .filter(|server| !server.is_empty());
    let service = header_markers(response)
        .first()
        .map(|(_, service)| *service)
        .or(server);
    for name in ["x-version", "x-api-version", "server"] {
        let value = response.header(name).unwrap_or("");
        if search(&NUMBER, value)?.is_some() {
            return Ok((service, Some(value)));
        }
    }
    Ok((service, None))
}

async fn classify_endpoint(
    host: &dyn ProbeHost,
    template: &HttpRequest,
    url: &str,
    rules: &RoeRules,
) -> Result<Vec<Value>, Fail> {
    let name = SplitUrl::parse(url)?.hostname();
    if name.is_empty() {
        return Ok(vec![json!({
            "url": url,
            "type": "invalid_url",
            "confirmed": false,
            "error": "URL has no hostname",
        })]);
    }
    let decision = rules.evaluate(&name);
    if !decision.allow {
        let mut reply = Map::new();
        reply.insert("url".into(), json!(url));
        reply.insert("type".into(), json!("roe_refused"));
        return Ok(vec![refusal(reply, &name, &decision).into()]);
    }
    let entry = |kind: &str, confirmed: bool, service: Option<&str>, version: Option<&str>| {
        json!({
            "url": url,
            "type": kind,
            "confirmed": confirmed,
            "service": service,
            "version": version,
        })
    };
    let types = classify_url(url)?;
    if types.is_empty() {
        return Ok(vec![entry("unknown", false, None, None)]);
    }
    let response = probe(host, template, url, rules).await?;
    let (confirmed, (service, version)) = match &response {
        Some(response) => (response.status < 404, identify(response)?),
        None => (false, (None, None)),
    };
    Ok(types
        .iter()
        .map(|(kind, _)| entry(kind, confirmed, service, version))
        .collect())
}

async fn ai_endpoint_classify(call: &ProbeCall, raw: &str) -> Result<String, Fail> {
    let urls = match serde_json::from_str(raw) {
        Ok(Value::Array(urls)) => urls,
        Ok(_) => return Ok(error_json("expected a JSON array of URL strings")),
        Err(_) => {
            return Ok(error_json(format!(
                "invalid JSON: {}",
                python_repr_str(raw)
            )));
        }
    };
    let host = &*call.host;
    let rules = RoeRules::load(host, call.workspace.as_deref());
    let template = request_template(host)?;
    let mut endpoints = Vec::new();
    for url in urls.iter().filter_map(Value::as_str) {
        endpoints.extend(classify_endpoint(host, &template, url, &rules).await?);
    }
    Ok(pretty(&json!({"endpoints": endpoints})))
}

fn ai_key_scan(content: &str) -> Result<String, Fail> {
    let keys = scan_keys(content)?;
    Ok(pretty(&json!({"count": keys.len(), "keys": keys})))
}

fn call<'a>(
    name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(async move {
        match name {
            "ai_surface_scan" => ai_surface_scan(call, text_arg(args, "target", "")).await,
            "ai_endpoint_classify" => {
                ai_endpoint_classify(call, text_arg(args, "urls_json", "")).await
            }
            _ => ai_key_scan(text_arg(args, "content", "")),
        }
    })
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        probe_tool(
            "ai_surface_scan",
            "Full AI infrastructure surface scan of a target host.\n\nWHEN TO USE: During recon to discover exposed AI/ML services, inference\nendpoints, model-serving infrastructure, and leaked AI API keys on a\ntarget. Performs TCP connect probes on known AI ports, HTTP fingerprinting\non open ports, AI endpoint pattern matching, and JS/HTML key scanning.\n\nEgress is refused before any probe when the engagement RoE is\nmissing, empty, or does not allow the target host.\n\nArgs:\n    target: IP address or hostname to scan (e.g. ``10.0.0.1`` or\n            ``target.example.com``).\n\nReturns:\n    JSON string with ``open_ai_ports``, ``detected_services``,\n    ``ai_endpoints``, ``leaked_keys``, and ``risk_score``.",
            &[("target", None)],
            call,
        ),
        probe_tool(
            "ai_endpoint_classify",
            "Classify a list of URLs as AI endpoints and confirm with HTTP probes.\n\nWHEN TO USE: When you have a list of discovered URLs and want to identify\nwhich ones serve AI inference, model-serving, or ML pipeline endpoints.\n\nMatches each URL against known AI endpoint patterns and optionally probes\nto confirm. A missing, empty, or out-of-scope RoE refuses egress, and a\nURL without a hostname is rejected instead of skipping the gate.\n\nArgs:\n    urls_json: JSON array of URL strings to classify, e.g.\n               ``'[\"http://10.0.0.1:8080/v1/models\"]'``.\n\nReturns:\n    JSON string with ``endpoints`` list of\n    ``{url, type, confirmed, service, version}``.",
            &[("urls_json", None)],
            call,
        ),
        probe_tool(
            "ai_key_scan",
            "Scan arbitrary content for leaked AI API keys.\n\nWHEN TO USE: When you have HTML, JavaScript, configuration files, or\nother text content and want to find exposed AI platform credentials\n(OpenAI, Anthropic, HuggingFace, Groq, Cohere, xAI, Perplexity,\nReplicate, AWS Bedrock/SageMaker keys).\n\nArgs:\n    content: Text content to scan (HTML, JS, config, etc.).\n\nReturns:\n    JSON string with ``count`` and ``keys`` list of\n    ``{key_redacted, pattern, line, provider}``.",
            &[("content", None)],
            call,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_ai_surface.json");

    #[tokio::test]
    async fn scans_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn graph_call_without_a_scope_is_refused() {
        let args = json!({"target": "127.0.0.1"});
        let reply = parity::invoke_in_graph(tools(), "ai_surface_scan", args, None).await;
        assert!(reply.contains("ROE_CONFIG_MISSING"), "{reply}");
    }
}
