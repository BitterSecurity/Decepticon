//! Technology fingerprints from the headers and the HTML body of one response.

use std::sync::LazyLock;

use fancy_regex::Regex;
use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::probe_host::{HttpRequest, HttpResponse, ProbeCall, probe_tool};
use super::roe_gate::{GateError, RoeRules, gated_get, refusal};
use crate::python_text::{prefix, regex, search};
use crate::python_tool::{pretty, text_arg};
use crate::python_url::SplitUrl;
use crate::python_value::python_repr_str;

const TIMEOUT: f64 = 15.0;
/// Front-end markers sit early in a page; the rest is not worth the scan time.
const MAX_BODY_CHARS: usize = 200_000;
/// Some servers hide their banner from clients that do not look like a browser.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

/// Name, category, a pattern that proves the product, and one whose group is
/// its version. No product is in both tables, so each is reported once.
type Signature = (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
);

/// Matched against lower-cased header names with their values, one per line.
const HEADER_SIGNATURES: &[Signature] = &[
    (
        "vllm",
        "ai-runtime",
        "(?<![a-z0-9])vllm(?![a-z0-9])",
        Some(r"vllm[/ ]v?([\d][\w.\-]*)"),
    ),
    (
        "ollama",
        "ai-runtime",
        "(?<![a-z0-9])ollama(?![a-z0-9])",
        Some(r"ollama[/ ]v?([\d][\w.\-]*)"),
    ),
    (
        "text-generation-inference",
        "ai-runtime",
        "text-generation-inference|x-prompt-tokens|x-compute-type",
        Some(r"text-generation-inference[/ ]v?([\d][\w.\-]*)"),
    ),
    (
        "litellm",
        "ai-proxy",
        "litellm",
        Some(r"x-litellm-version:\s*v?([\d][\w.\-]*)"),
    ),
    (
        "mlflow",
        "ai-framework",
        "(?<![a-z0-9])mlflow(?![a-z0-9])",
        Some(r"mlflow[/ ]v?([\d][\w.\-]*)"),
    ),
    (
        "ray",
        "ai-framework",
        "(?<![a-z0-9-])ray(?![a-z0-9-])",
        Some(r"\bray[/ ]v?([\d][\w.\-]*)"),
    ),
    (
        "nginx",
        "web-server",
        "(?<![a-z0-9])nginx(?![a-z0-9])",
        Some(r"nginx/([\d][\w.]*)"),
    ),
    (
        "apache",
        "web-server",
        "(?<![a-z0-9])apache(?![a-z0-9])",
        Some(r"apache/([\d][\w.]*)"),
    ),
    (
        "openresty",
        "web-server",
        "(?<![a-z0-9])openresty(?![a-z0-9])",
        Some(r"openresty/([\d][\w.]*)"),
    ),
    (
        "caddy",
        "web-server",
        "(?<![a-z0-9])caddy(?![a-z0-9])",
        Some(r"caddy/([\d][\w.]*)"),
    ),
    (
        "gunicorn",
        "web-server",
        "(?<![a-z0-9])gunicorn(?![a-z0-9])",
        Some(r"gunicorn/([\d][\w.]*)"),
    ),
    (
        "uvicorn",
        "web-server",
        "(?<![a-z0-9])uvicorn(?![a-z0-9])",
        Some(r"uvicorn/([\d][\w.]*)"),
    ),
    (
        "werkzeug",
        "web-server",
        "(?<![a-z0-9])werkzeug(?![a-z0-9])",
        Some(r"werkzeug/([\d][\w.]*)"),
    ),
    (
        "microsoft-iis",
        "web-server",
        "microsoft-iis",
        Some(r"microsoft-iis/([\d][\w.]*)"),
    ),
    (
        "envoy",
        "web-server",
        "(?<![a-z0-9])envoy(?![a-z0-9])",
        Some(r"envoy/([\d][\w.]*)"),
    ),
    (
        "cloudflare",
        "web-server",
        "(?<![a-z0-9])cloudflare(?![a-z0-9])",
        None,
    ),
    (
        "express",
        "web-framework",
        "(?<![a-z0-9])express(?![a-z0-9])",
        None,
    ),
    (
        "asp.net",
        "web-framework",
        r"asp\.net",
        Some(r"x-aspnet-version:\s*([\d][\w.]*)"),
    ),
    (
        "php",
        "language-runtime",
        "(?<![a-z0-9])php(?![a-z0-9])",
        Some(r"php/([\d][\w.]*)"),
    ),
];
const BODY_SIGNATURES: &[Signature] = &[
    (
        "next.js",
        "web-framework",
        "/_next/static/|__NEXT_DATA__",
        Some(r#""buildId":"[^"]+","[^}]*?"version":"([\d][\w.\-]*)""#),
    ),
    ("nuxt.js", "web-framework", "__NUXT__|/_nuxt/", None),
    (
        "react",
        "web-framework",
        r"data-reactroot|react-dom|\breact@",
        Some(r"react@([\d][\w.\-]*)"),
    ),
    (
        "vue.js",
        "web-framework",
        r"data-v-app|__vue__|\bvue@",
        Some(r"vue(?:@|\.js v)([\d][\w.\-]*)"),
    ),
    (
        "angular",
        "web-framework",
        r"ng-version|\bng-app\b",
        Some(r#"ng-version="([\d][\w.\-]*)""#),
    ),
    (
        "svelte",
        "web-framework",
        "svelte-[0-9a-z]{6}|__sveltekit",
        None,
    ),
    (
        "jquery",
        "web-framework",
        "jquery",
        Some(r"jquery[.-]?v?([\d]+\.[\d]+\.[\d]+)"),
    ),
    (
        "bootstrap",
        "web-framework",
        "bootstrap",
        Some(r"bootstrap[.-/]v?([\d]+\.[\d]+\.[\d]+)"),
    ),
    (
        "gradio",
        "ai-framework",
        "gradio",
        Some(r"gradio[/-]v?([\d][\w.\-]*)"),
    ),
    (
        "streamlit",
        "ai-framework",
        "streamlit",
        Some(r#""streamlitVersion":"([\d][\w.\-]*)""#),
    ),
    ("open-webui", "ai-framework", "open webui|open-webui", None),
    ("comfyui", "ai-framework", "comfyui", None),
    ("chainlit", "ai-framework", "chainlit", None),
    (
        "transformers.js",
        "ai-sdk-client",
        r"@xenova/transformers|transformers\.js",
        None,
    ),
    (
        "openai-sdk",
        "ai-sdk-client",
        r"api\.openai\.com|cdn\.jsdelivr\.net/npm/openai",
        None,
    ),
    (
        "anthropic-sdk",
        "ai-sdk-client",
        r"api\.anthropic\.com|@anthropic-ai/sdk",
        None,
    ),
];

struct Compiled {
    name: &'static str,
    category: &'static str,
    marker: Regex,
    version: Option<Regex>,
}

fn compile(signatures: &[Signature]) -> Vec<Compiled> {
    let ignore_case = |pattern: &str| regex(&format!("(?i){pattern}"));
    signatures
        .iter()
        .map(|(name, category, marker, version)| Compiled {
            name,
            category,
            marker: ignore_case(marker),
            version: version.map(ignore_case),
        })
        .collect()
}

fn detect(text: &str, signatures: &[Compiled], source: &str) -> Result<Vec<Value>, Fail> {
    let mut found = Vec::new();
    for signature in signatures {
        if search(&signature.marker, text)?.is_none() {
            continue;
        }
        let version = match &signature.version {
            Some(pattern) => search(pattern, text)?.and_then(|found| found.get(1)),
            None => None,
        };
        found.push(json!({
            "key": format!("{}:{}", signature.category, signature.name),
            "name": signature.name,
            "category": signature.category,
            "version": version.map(|version| version.as_str()),
            "detected_by": [source],
        }));
    }
    Ok(found)
}

fn technologies(response: &HttpResponse) -> Result<Vec<Value>, Fail> {
    static HEADERS: LazyLock<Vec<Compiled>> = LazyLock::new(|| compile(HEADER_SIGNATURES));
    static BODY: LazyLock<Vec<Compiled>> = LazyLock::new(|| compile(BODY_SIGNATURES));
    let headers: Vec<_> = response
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect();
    let mut found = detect(&headers.join("\n"), &HEADERS, "http-header")?;
    let body = response.text();
    found.extend(detect(prefix(&body, MAX_BODY_CHARS), &BODY, "html-body")?);
    Ok(found)
}

async fn detect_tech_stack(call: &ProbeCall, url: &str) -> Result<String, Fail> {
    let host = SplitUrl::parse(url)?.hostname();
    if host.is_empty() {
        let error = format!("invalid url: {}", python_repr_str(url));
        return Ok(pretty(&json!({"error": error, "url": url})));
    }
    let mut reply = Map::new();
    reply.insert("url".into(), json!(url));
    let rules = RoeRules::load(&*call.host, call.workspace.as_deref());
    let request = HttpRequest::new("GET", url, TIMEOUT).header("user-agent", USER_AGENT);
    let response = match gated_get(&*call.host, &request, &rules).await {
        Ok(response) => response,
        Err(GateError::Refused(host, decision)) => {
            return Ok(pretty(&refusal(reply, &host, &decision).into()));
        }
        Err(GateError::Http(error)) => {
            reply.insert("error".into(), json!(error.shown()));
            return Ok(pretty(&reply.into()));
        }
        Err(GateError::Raised(error)) => return Err(error),
    };
    let headers: Map<String, Value> = response
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), json!(value)))
        .collect();
    Ok(pretty(&json!({
        "url": response.url,
        "scope": "allowed",
        "status_code": response.status,
        "server": response.header("server"),
        "headers": headers,
        "technologies": technologies(&response)?,
    })))
}

fn call<'a>(
    _name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(detect_tech_stack(call, text_arg(args, "url", "")))
}

pub fn tools() -> Vec<ToolRef> {
    vec![probe_tool(
        "detect_tech_stack",
        "Fingerprint a live URL's technology stack via headers and HTML body.\n\nWHEN TO USE: During recon, to identify the web server, web framework,\nlanguage runtime, and — especially — any exposed AI inference runtime\n(vLLM, Ollama, LiteLLM, MLflow, text-generation-inference) or AI\nfront-end (Gradio, Streamlit, Open WebUI, ComfyUI) on a target.\n\nPerforms ONE GET (following redirects, each hop re-checked against\nthe RoE) and runs two signature engines: a header/banner engine and an\nHTML-body engine. Egress is refused before any request is sent when\nthe engagement RoE is missing, empty, or does not allow the host.\n\nArgs:\n    url: Absolute target URL (e.g. ``https://target.example/``).\n\nReturns:\n    JSON string with the final URL, status code, response headers, and a\n    ``technologies`` list of ``{name, category, version, detected_by}``.",
        &[("url", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_tech_detection.json");

    #[tokio::test]
    async fn detections_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn graph_call_without_a_scope_is_refused() {
        let args = json!({"url": "http://127.0.0.1:9/"});
        let reply = parity::invoke_in_graph(tools(), "detect_tech_stack", args, None).await;
        assert!(reply.contains("ROE_CONFIG_MISSING"), "{reply}");
    }
}
