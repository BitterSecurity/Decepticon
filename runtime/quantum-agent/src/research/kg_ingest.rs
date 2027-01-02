//! Pure parsers for legacy Python KG scanner outputs and API documents.
//!
//! Callers own artifact access, engagement authorization, and the atomic
//! `kg_record` write. No scanner command or graph connection is opened here.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

use indexmap::IndexMap;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::web::oauth::unquote;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScannerKind {
    NmapXml,
    NucleiJsonl,
    HttpxJsonl,
    Sarif,
}

impl FromStr for ScannerKind {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "nmap_xml" => Ok(Self::NmapXml),
            "nuclei_jsonl" => Ok(Self::NucleiJsonl),
            "httpx_jsonl" => Ok(Self::HttpxJsonl),
            "sarif" => Ok(Self::Sarif),
            _ => Err("unknown built-in scanner kind"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct ParsedScan {
    pub observations: Vec<Value>,
    /// Python adapter summary before the graph writer adds `records`.
    pub summary: Value,
}

pub fn parse(kind: ScannerKind, artifact: &[u8]) -> Result<ParsedScan, String> {
    let text = std::str::from_utf8(artifact).map_err(|error| format!("invalid UTF-8: {error}"))?;
    match kind {
        ScannerKind::NmapXml => nmap(text),
        ScannerKind::NucleiJsonl => Ok(nuclei(text)),
        ScannerKind::HttpxJsonl => Ok(httpx(text)),
        ScannerKind::Sarif => sarif(text),
    }
}

#[derive(Deserialize)]
struct ApiDocument {
    #[serde(default)]
    paths: Option<ApiPaths>,
    #[serde(flatten)]
    fields: IndexMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ApiPaths {
    Routes(IndexMap<String, ApiRoute>),
    #[allow(dead_code)] // Accept unsupported `paths` values without rejecting a Postman document.
    Other(Value),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ApiRoute {
    Methods(IndexMap<String, Value>),
    #[allow(dead_code)] // Python ignores route entries that are not objects.
    Other(Value),
}

fn has_external_ref(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            (key == "$ref" && value.as_str().is_some_and(is_external_ref))
                || has_external_ref(value)
        }),
        Value::Array(items) => items.iter().any(has_external_ref),
        _ => false,
    }
}

fn is_external_ref(reference: &str) -> bool {
    let cleaned = python_url_clean(reference);
    let (scheme, rest) = python_scheme_and_rest(&cleaned);
    !scheme.is_empty()
        || rest
            .strip_prefix("//")
            .is_some_and(|authority| authority.find(['/', '?', '#']).unwrap_or(authority.len()) > 0)
}

fn python_url_clean(value: &str) -> String {
    value
        .trim_start_matches(|ch: char| (ch as u32) <= 0x20)
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
        .collect()
}

fn python_scheme_and_rest(value: &str) -> (&str, &str) {
    let Some((candidate, rest)) = value.split_once(':') else {
        return ("", value);
    };
    let mut chars = candidate.chars();
    if chars.next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        (candidate, rest)
    } else {
        ("", value)
    }
}

fn postman_url_path(raw_url: &str) -> String {
    let cleaned = python_url_clean(raw_url);
    let (scheme, rest) = python_scheme_and_rest(&cleaned);
    let path_and_query = if let Some(authority) = rest.strip_prefix("//") {
        let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        &authority[end..]
    } else {
        rest
    };
    let path = path_and_query.split(['?', '#']).next().unwrap_or("");
    let scheme_uses_params = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "" | "ftp"
            | "hdl"
            | "prospero"
            | "http"
            | "imap"
            | "https"
            | "shttp"
            | "rtsp"
            | "rtsps"
            | "rtspu"
            | "sip"
            | "sips"
            | "mms"
            | "sftp"
            | "tel"
    );
    if scheme_uses_params {
        let final_segment = path.rfind('/').map_or(0, |slash| slash + 1);
        if let Some(params) = path[final_segment..].find(';') {
            return path[..final_segment + params].into();
        }
    }
    path.into()
}

fn api_document(text: &str, is_yaml: bool) -> Result<ApiDocument, String> {
    let parse_error = |error: String| format!("API document parse failed: {error}");
    let plain: Value = if is_yaml {
        serde_yaml::from_str(text).map_err(|error| parse_error(error.to_string()))?
    } else {
        serde_json::from_str(text).map_err(|error| parse_error(error.to_string()))?
    };
    if !plain.is_object() {
        return Err(parse_error("API document must be an object".into()));
    }
    if has_external_ref(&plain) {
        return Err(parse_error("external $ref is not supported".into()));
    }
    if is_yaml {
        serde_yaml::from_str(text).map_err(|error| parse_error(error.to_string()))
    } else {
        serde_json::from_str(text).map_err(|error| parse_error(error.to_string()))
    }
}

fn python_string(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

fn postman_url(request: &Value) -> String {
    let url = &request["url"];
    if let Some(raw) = url.as_str() {
        return raw.into();
    }
    let Some(url) = url.as_object() else {
        return String::new();
    };
    if let Some(raw) = url.get("raw").and_then(Value::as_str) {
        return raw.into();
    }
    let join = |value: Option<&Value>, separator: &str| -> String {
        match value {
            Some(Value::Array(items)) => items
                .iter()
                .map(python_string)
                .collect::<Vec<_>>()
                .join(separator),
            Some(value) => python_string(value),
            None => String::new(),
        }
    };
    let host = join(url.get("host"), ".");
    let path = join(url.get("path"), "/");
    let protocol = match url.get("protocol") {
        Some(Value::Null | Value::Bool(false)) | None => "https".into(),
        Some(Value::String(value)) if value.is_empty() => "https".into(),
        Some(Value::Number(value)) if value.as_f64() == Some(0.0) => "https".into(),
        Some(Value::Array(value)) if value.is_empty() => "https".into(),
        Some(Value::Object(value)) if value.is_empty() => "https".into(),
        Some(value) => python_string(value),
    };
    if host.is_empty() {
        format!("/{path}")
    } else {
        format!("{protocol}://{host}/{path}")
    }
}

fn postman_operations(items: &Value, operations: &mut Vec<(String, String, String, Value)>) {
    let Some(items) = items.as_array() else {
        return;
    };
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        postman_operations(item.get("item").unwrap_or(&Value::Null), operations);
        let request = item.get("request").unwrap_or(&Value::Null);
        if !request.is_object() {
            continue;
        }
        let raw_url = postman_url(request);
        if raw_url.is_empty() {
            continue;
        }
        let method = fallback(field(request, "method"), "GET").to_uppercase();
        let route = fallback(postman_url_path(&raw_url), "/");
        operations.push((method, route, raw_url, json!({})));
    }
}

/// Parse an OpenAPI or Postman artifact without reading the filesystem or contacting targets.
/// The caller supplies the filename for format selection and the SourceFile label.
pub fn parse_api_spec(source_file_name: &str, artifact: &[u8]) -> Result<ParsedScan, String> {
    let text = std::str::from_utf8(artifact)
        .map_err(|error| format!("API document parse failed: invalid UTF-8: {error}"))?;
    let path = Path::new(source_file_name);
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let is_yaml = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("yaml") || extension.eq_ignore_ascii_case("yml")
        });
    let document = api_document(text, is_yaml)?;
    let source_hash = format!("{:x}", Sha256::digest(artifact))[..16].to_owned();
    let source_key = format!("api-spec::{source_hash}");
    let mut operations: Vec<(String, String, String, Value)> = Vec::new();
    let source = if let Some(ApiPaths::Routes(paths)) = document.paths.as_ref() {
        if document.fields.contains_key("openapi") || document.fields.contains_key("swagger") {
            let base_url = document
                .fields
                .get("servers")
                .and_then(Value::as_array)
                .and_then(|servers| servers.first())
                .and_then(|server| server.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            for (route, item) in paths {
                if let ApiRoute::Methods(methods) = item {
                    for (method, operation) in methods {
                        if matches!(
                            method.to_ascii_lowercase().as_str(),
                            "delete"
                                | "get"
                                | "head"
                                | "options"
                                | "patch"
                                | "post"
                                | "put"
                                | "trace"
                        ) && operation.is_object()
                        {
                            operations.push((
                                method.to_uppercase(),
                                route.clone(),
                                base_url.into(),
                                operation.clone(),
                            ));
                        }
                    }
                }
            }
            "openapi"
        } else if document.fields.get("info").is_some_and(Value::is_object)
            && document.fields.contains_key("item")
        {
            postman_operations(&document.fields["item"], &mut operations);
            "postman"
        } else {
            return Ok(ParsedScan {
                observations: Vec::new(),
                summary: json!({"error":"unsupported API document: expected OpenAPI or Postman collection","operations":0}),
            });
        }
    } else if document.fields.get("info").is_some_and(Value::is_object)
        && document.fields.contains_key("item")
    {
        postman_operations(&document.fields["item"], &mut operations);
        "postman"
    } else {
        return Ok(ParsedScan {
            observations: Vec::new(),
            summary: json!({"error":"unsupported API document: expected OpenAPI or Postman collection","operations":0}),
        });
    };
    let mut observations = Vec::new();
    let mut operation_keys = Vec::new();
    for (method, route, base_url, operation) in operations {
        let key = format!("{source_key}::{method}::{route}");
        operation_keys.push(key.clone());
        observations.push(json!({
            "kind":"Entrypoint",
            "key":key,
            "label":format!("{method} {route}"),
            "props":{
                "api_operation":true,
                "method":method,
                "path":route,
                "base_url":base_url,
                "operation_id":operation.get("operationId").and_then(Value::as_str).unwrap_or(""),
                "parameter_count":operation.get("parameters").and_then(Value::as_array).map_or(0, Vec::len),
                "source":source,
                "execution_state":"imported",
                "requires_roe":true,
            }
        }));
    }
    if observations.is_empty() {
        return Ok(ParsedScan {
            observations,
            summary: json!({"source":source,"operations":0,"records":{"created":0,"merged":0,"edges":0}}),
        });
    }
    observations.push(json!({
        "kind":"SourceFile", "key":source_key, "label":filename,
        "props":{"source":source,"sha256":source_hash},
        "edges_out":operation_keys.iter().map(|key| edge(key,"CONTAINS",1.0)).collect::<Vec<_>>()
    }));
    Ok(ParsedScan {
        observations,
        summary: json!({"source":source,"operations":operation_keys.len()}),
    })
}

fn field(value: &Value, key: &str) -> String {
    let value = &value[key];
    match value {
        Value::String(value) => value.clone(),
        Value::Null | Value::Bool(false) => String::new(),
        Value::Array(value) if value.is_empty() => String::new(),
        Value::Object(value) if value.is_empty() => String::new(),
        Value::Number(value) if value.as_f64() == Some(0.0) => String::new(),
        _ => value.to_string(),
    }
}

fn fallback(value: String, default: &str) -> String {
    if value.is_empty() {
        default.into()
    } else {
        value
    }
}

fn edge(to_key: &str, kind: &str, weight: f64) -> Value {
    json!({"to_key": to_key, "kind": kind, "weight": weight})
}

fn technology(
    category: &str,
    product: &str,
    detected_by: &str,
    source: &str,
    guess: bool,
) -> (Value, Value) {
    let key = format!("{category}:{product}");
    let mut props = json!({"name": product, "category": category, "detected_by": detected_by, "source": source});
    if guess {
        props["guess"] = json!(true);
    }
    let node = json!({"kind": "Technology", "key": key, "label": product, "props": props});
    let runs = json!({"to_key": key, "kind": "RUNS", "props": {"detected_by": detected_by}});
    (node, runs)
}

fn port_technology(port: i64) -> Option<(Value, Value)> {
    let (category, product, guess) = match port {
        11434 => ("ai-runtime", "ollama", false),
        7860 => ("ai-framework", "gradio", true),
        8265 => ("ai-framework", "ray", true),
        _ => return None,
    };
    Some(technology(category, product, "port-catalog", "nmap", guess))
}

fn banner_technology(banner: &str) -> Option<(Value, Value)> {
    let normalized = banner.to_ascii_lowercase();
    for (marker, category, product) in [
        ("ollama", "ai-runtime", "ollama"),
        ("vllm", "ai-runtime", "vllm"),
        (
            "text-generation-inference",
            "ai-runtime",
            "text-generation-inference",
        ),
        ("llama.cpp", "ai-runtime", "llama.cpp"),
        ("litellm", "ai-proxy", "litellm"),
        ("mlflow", "ai-framework", "mlflow"),
    ] {
        for (start, _) in normalized.match_indices(marker) {
            let before = normalized[..start].chars().next_back();
            let after = normalized[start + marker.len()..].chars().next();
            if !before.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && !after.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            {
                return Some(technology(category, product, "nmap-banner", "nmap", false));
            }
        }
    }
    None
}

fn path_technology(path: &str, status: Option<i64>) -> Option<(Value, Value)> {
    if status == Some(404) {
        return None;
    }
    let path = path
        .split('?')
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let (category, product) = match path.as_str() {
        "/api/tags" | "/api/version" | "/api/generate" | "/api/chat" => ("ai-runtime", "ollama"),
        "/v1/chat/completions" | "/v1/completions" | "/v1/embeddings" | "/v1/models" => {
            ("ai-runtime", "openai-compatible-api")
        }
        _ if path.starts_with("/sdapi/v1") => ("ai-framework", "automatic1111"),
        _ => return None,
    };
    Some(technology(
        category,
        product,
        "endpoint-path",
        "httpx",
        false,
    ))
}

fn title_technology(title: &str) -> Option<(Value, Value)> {
    let title = title.trim().to_ascii_lowercase();
    for (marker, product) in [
        ("comfyui", "comfyui"),
        ("open webui", "open-webui"),
        ("text generation web ui", "text-generation-webui"),
        ("stable diffusion", "stable-diffusion"),
    ] {
        if title.contains(marker) {
            return Some(technology(
                "ai-framework",
                product,
                "frontend-title",
                "httpx",
                true,
            ));
        }
    }
    None
}

fn header_technology(headers: &Value) -> Option<(Value, Value)> {
    let keys = headers
        .as_object()?
        .keys()
        .map(|key| key.to_ascii_lowercase())
        .collect::<Vec<_>>();
    for (marker, category, product) in [
        ("litellm", "ai-proxy", "litellm"),
        ("x_compute_type", "ai-runtime", "text-generation-inference"),
        ("x_prompt_tokens", "ai-runtime", "text-generation-inference"),
    ] {
        if keys.iter().any(|key| key.contains(marker)) {
            return Some(technology(category, product, "http-header", "httpx", true));
        }
    }
    None
}

fn add_technology(
    observations: &mut Vec<Value>,
    service: &mut Value,
    hits: impl IntoIterator<Item = Option<(Value, Value)>>,
) {
    let mut seen = HashSet::new();
    for (node, runs) in hits.into_iter().flatten() {
        let key = node["key"].as_str().unwrap_or("");
        if seen.insert(key.to_owned()) {
            observations.push(node);
            service["edges_out"]
                .as_array_mut()
                .expect("service edges initialized")
                .push(runs);
        }
    }
    if service["edges_out"].as_array().is_some_and(Vec::is_empty) {
        service
            .as_object_mut()
            .expect("service object")
            .remove("edges_out");
    }
}

fn attr(element: &BytesStart<'_>, name: &str) -> Result<Option<String>, String> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| format!("nmap xml parse failed: {error}"))?;
        if attribute.key.as_ref() == name {
            return attribute
                .normalized_value(quick_xml::XmlVersion::default())
                .map(|value| Some(value.into_owned()))
                .map_err(|error| format!("nmap xml parse failed: {error}"));
        }
    }
    Ok(None)
}

#[derive(Default)]
struct NmapHost {
    up: bool,
    address: Option<String>,
    ipv4: Option<String>,
    hostname: String,
    ports: Vec<NmapPort>,
}

#[derive(Default)]
struct NmapPort {
    port: Option<i64>,
    protocol: String,
    open: bool,
    name: String,
    product: String,
    version: String,
}

fn nmap(text: &str) -> Result<ParsedScan, String> {
    let mut reader = Reader::from_str(text);
    let mut stack: Vec<String> = Vec::new();
    let mut host: Option<NmapHost> = None;
    let mut port: Option<NmapPort> = None;
    let mut observations = Vec::new();
    let (mut hosts, mut services, mut entrypoints) = (0, 0, 0);
    let mut saw_root = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("nmap xml parse failed: {e}"))?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::DocType(_) => return Err("nmap xml parse failed: DTD is forbidden".into()),
            Event::Start(e) | Event::Empty(e) => {
                if stack.is_empty() {
                    if saw_root {
                        return Err("nmap xml parse failed: multiple roots".into());
                    }
                    saw_root = true;
                }
                let name = e.name().as_ref().to_owned();
                let parent = stack.last().map(String::as_str);
                match name.as_str() {
                    "host" if stack.len() == 1 && parent == Some("nmaprun") => {
                        host = Some(NmapHost {
                            up: true,
                            ..Default::default()
                        })
                    }
                    "status" if parent == Some("host") => {
                        if let Some(h) = &mut host {
                            h.up = attr(&e, "state")?.is_none_or(|v| v == "up");
                        }
                    }
                    "address" if parent == Some("host") => {
                        if let Some(h) = &mut host
                            && let Some(ip) = attr(&e, "addr")?
                        {
                            if attr(&e, "addrtype")?.as_deref() == Some("ipv4") {
                                h.ipv4 = Some(ip.clone());
                            }
                            if h.address.is_none() {
                                h.address = Some(ip);
                            }
                        }
                    }
                    "hostname" if parent == Some("hostnames") => {
                        if let Some(h) = &mut host
                            && h.hostname.is_empty()
                        {
                            h.hostname = attr(&e, "name")?.unwrap_or_default();
                        }
                    }
                    "port" if parent == Some("ports") => {
                        port = Some(NmapPort {
                            port: attr(&e, "portid")?.and_then(|v| v.parse().ok()),
                            protocol: attr(&e, "protocol")?.unwrap_or_else(|| "tcp".into()),
                            ..Default::default()
                        })
                    }
                    "state" if parent == Some("port") => {
                        if let Some(p) = &mut port {
                            p.open = attr(&e, "state")?.as_deref() == Some("open");
                        }
                    }
                    "service" if parent == Some("port") => {
                        if let Some(p) = &mut port {
                            p.name = attr(&e, "name")?.unwrap_or_else(|| "unknown".into());
                            p.product = attr(&e, "product")?.unwrap_or_default();
                            p.version = attr(&e, "version")?.unwrap_or_default();
                        }
                    }
                    _ => {}
                }
                if !empty {
                    stack.push(name);
                } else if name == "port"
                    && let (Some(h), Some(p)) = (&mut host, port.take())
                {
                    h.ports.push(p);
                }
            }
            Event::End(e) => {
                let name = e.name();
                if stack.pop().as_deref() != Some(name.as_ref()) {
                    return Err("nmap xml parse failed: mismatched tag".into());
                }
                if name.as_ref() == "port"
                    && let (Some(h), Some(p)) = (&mut host, port.take())
                {
                    h.ports.push(p);
                }
                if name.as_ref() == "host"
                    && let Some(h) = host.take()
                {
                    if !h.up {
                        continue;
                    }
                    let Some(ip) = h.ipv4.or(h.address).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let label = if h.hostname.is_empty() {
                        ip.clone()
                    } else {
                        h.hostname.clone()
                    };
                    let mut host_edges = Vec::new();
                    for p in h.ports {
                        if !p.open {
                            continue;
                        }
                        let Some(port_no) = p.port else {
                            continue;
                        };
                        let svc_key = format!("service::{ip}:{port_no}");
                        host_edges.push(edge(&svc_key, "HOSTS", 0.5));
                        let mut service = json!({"kind":"Service","key":svc_key,"label":format!("{ip}:{port_no}/{}",p.protocol),
                            "props":{"port":port_no,"protocol":p.protocol,"service":fallback(p.name.clone(), "unknown"),
                                "product":p.product,"version":p.version,"source":"nmap"},"edges_out":[]});
                        let banner = [p.product.as_str(), p.version.as_str(), p.name.as_str()]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        add_technology(
                            &mut observations,
                            &mut service,
                            [port_technology(port_no), banner_technology(&banner)],
                        );
                        observations.push(service);
                        services += 1;
                        if [80, 443, 8000, 8080, 8443, 8888].contains(&port_no) {
                            let scheme = if [443, 8443].contains(&port_no) {
                                "https"
                            } else {
                                "http"
                            };
                            let url = format!("{scheme}://{label}:{port_no}/");
                            observations.push(json!({"kind":"Entrypoint","key":format!("entrypoint::{url}"),"label":url,
                                "props":{"scheme":scheme,"host":label,"port":port_no,"source":"nmap"}}));
                            entrypoints += 1;
                        }
                    }
                    observations.push(json!({"kind":"Host","key":format!("host::{ip}"),"label":label,
                        "props":{"ip":ip,"hostname":h.hostname,"explored":true,"source":"nmap"},"edges_out":host_edges}));
                    hosts += 1;
                }
            }
            Event::Text(e)
                if stack.is_empty() && !e.as_ref().bytes().all(|b| b.is_ascii_whitespace()) =>
            {
                return Err("nmap xml parse failed: text outside root".into());
            }
            Event::CData(_) if stack.is_empty() => {
                return Err("nmap xml parse failed: CDATA outside root".into());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_root || !stack.is_empty() {
        return Err("nmap xml parse failed: unclosed tag".into());
    }
    if hosts == 0 {
        return Ok(ParsedScan {
            observations,
            summary: json!({"hosts":0,"services":0,"entrypoints":0}),
        });
    }
    Ok(ParsedScan {
        observations,
        summary: json!({"hosts":hosts,"services":services,"entrypoints":entrypoints}),
    })
}

fn jsonl(text: &str) -> impl Iterator<Item = Result<Value, ()>> + '_ {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(|_| ()))
}

fn explicit_url_port(target: &str) -> Option<u16> {
    let authority = target.split_once("://")?.1.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    host_port.rsplit_once(':')?.1.parse().ok()
}

fn python_url_hostname(raw_url: &str) -> Option<String> {
    let authority = raw_url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split_once(']')?.0
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_lowercase())
}

fn raw_url_path(raw_url: &str) -> &str {
    let after_scheme = raw_url.split_once(':').map_or(raw_url, |(_, rest)| rest);
    let path = if let Some(authority) = after_scheme.strip_prefix("//") {
        let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        &authority[end..]
    } else {
        after_scheme
    };
    path.split(['?', '#']).next().unwrap_or("")
}

fn nuclei(text: &str) -> ParsedScan {
    let mut observations = Vec::new();
    let (mut parsed, mut skipped) = (0, 0);
    for record in jsonl(text) {
        let Ok(record) = record else {
            skipped += 1;
            continue;
        };
        let Some(obj) = record.as_object() else {
            skipped += 1;
            continue;
        };
        parsed += 1;
        let info = obj
            .get("info")
            .filter(|v| v.is_object())
            .unwrap_or(&Value::Null);
        let severity = fallback(field(info, "severity"), "info").to_ascii_lowercase();
        let rule = fallback(field(&record, "template-id"), "unknown-template");
        let target = fallback(
            fallback(field(&record, "matched-at"), &field(&record, "host")),
            "unknown-target",
        );
        let key = format!("vuln::nuclei::{rule}::{target}");
        let tags = info["tags"]
            .as_array()
            .map_or(json!([]), |tags| json!(tags));
        observations.push(json!({"kind":"Vulnerability","key":key,"label":format!("[nuclei:{rule}] {target}"),
            "props":{"scanner":"nuclei","rule_id":rule,"severity":severity,"target":target,"tags":tags}}));
        if let Ok(url) = Url::parse(&target)
            && url.has_host()
        {
            observations.push(json!({"kind":"Entrypoint","key":format!("entrypoint::{target}"),"label":target,
                "props":{"scheme":url.scheme(),"host":python_url_hostname(&target).unwrap_or_default(),"port":explicit_url_port(&target),"source":"nuclei"},
                "edges_out":[edge(&key,"HAS_VULN",0.4)]}));
        }
    }
    let summary = if observations.is_empty() {
        json!({"parsed":parsed,"skipped":skipped,"ingested":0})
    } else {
        json!({"parsed":parsed,"skipped":skipped})
    };
    ParsedScan {
        observations,
        summary,
    }
}

fn httpx(text: &str) -> ParsedScan {
    let mut observations = Vec::new();
    let (mut parsed, mut skipped) = (0, 0);
    for row in jsonl(text) {
        let Ok(row) = row else {
            skipped += 1;
            continue;
        };
        if !row.is_object() {
            skipped += 1;
            continue;
        }
        parsed += 1;
        let raw_url = fallback(field(&row, "url"), &field(&row, "input"));
        let raw_url = raw_url.trim();
        if raw_url.is_empty() {
            skipped += 1;
            continue;
        }
        let parsed_url = Url::parse(raw_url).ok();
        let url_hostname = parsed_url
            .as_ref()
            .and_then(|_| python_url_hostname(raw_url))
            .unwrap_or_default();
        let host = fallback(field(&row, "host"), &url_hostname)
            .trim()
            .to_lowercase();
        if host.is_empty() {
            skipped += 1;
            continue;
        }
        let scheme = parsed_url.as_ref().map_or("http", Url::scheme);
        let port = row["port"]
            .as_i64()
            .filter(|port| *port != 0)
            .or_else(|| field(&row, "port").parse().ok())
            .or_else(|| parsed_url.as_ref().and_then(Url::port).map(i64::from))
            .unwrap_or(if scheme == "https" { 443 } else { 80 });
        let status = &row["status-code"];
        let svc_key = format!("service::{host}:{port}");
        let mut service = json!({"kind":"Service","key":svc_key,"label":format!("{host}:{port}/tcp"),
            "props":{"port":port,"scheme":scheme,"status_code":status,"source":"httpx"},"edges_out":[]});
        add_technology(
            &mut observations,
            &mut service,
            [
                path_technology(raw_url_path(raw_url), status.as_i64()),
                title_technology(row["title"].as_str().unwrap_or("")),
                header_technology(&row["header"]),
            ],
        );
        observations.push(
            json!({"kind":"Host","key":format!("host::{host}"),"label":host,
            "props":{"hostname":host,"source":"httpx"}}),
        );
        observations.push(service);
        observations.push(json!({"kind":"Entrypoint","key":format!("entrypoint::{raw_url}"),"label":raw_url,
            "props":{"host":host,"scheme":scheme,"port":port,"status_code":status,"source":"httpx"}}));
    }
    let summary = if observations.is_empty() {
        json!({"parsed":parsed,"skipped":skipped,"ingested":0})
    } else {
        json!({"parsed":parsed,"skipped":skipped})
    };
    ParsedScan {
        observations,
        summary,
    }
}

/// Every rule of a SARIF run by id, the driver's first.
fn sarif_rules(run: &Value) -> HashMap<&str, &Value> {
    let tool = &run["tool"];
    let extensions = tool["extensions"].as_array().into_iter().flatten();
    let mut by_id = HashMap::new();
    for rule in std::iter::once(&tool["driver"])
        .chain(extensions)
        .flat_map(|component| component["rules"].as_array().into_iter().flatten())
    {
        if let Some(id) = rule["id"].as_str() {
            by_id.entry(id).or_insert(rule);
        }
    }
    by_id
}

/// A CVSS-like score, or a severity word as some Semgrep rules carry.
fn security_severity(value: &Value) -> Option<&'static str> {
    let score = match value {
        Value::String(text) => {
            let text = text.trim().to_ascii_lowercase();
            if let Some(word) = ["critical", "high", "medium", "low", "info"]
                .into_iter()
                .find(|word| *word == text)
            {
                return Some(word);
            }
            text.parse().ok()?
        }
        _ => value.as_f64()?,
    };
    match score {
        9.0..=10.0 => Some("critical"),
        7.0..9.0 => Some("high"),
        4.0..7.0 => Some("medium"),
        0.1..4.0 => Some("low"),
        0.0..0.1 => Some("info"),
        _ => None,
    }
}

fn sarif_severity(result: &Value, rule: &Value) -> &'static str {
    if let Some(severity) = [result, rule]
        .into_iter()
        .find_map(|source| security_severity(&source["properties"]["security-severity"]))
    {
        return severity;
    }
    // Semgrep and others state the level once, on the rule.
    let default = fallback(field(&rule["defaultConfiguration"], "level"), "warning");
    match fallback(field(result, "level"), &default)
        .to_ascii_lowercase()
        .as_str()
    {
        "error" => "high",
        "warning" => "medium",
        "note" => "low",
        _ => "info",
    }
}

fn sarif_cwes(result: &Value, rule: &Value) -> Vec<String> {
    static CWE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bcwe[-:]?0*([1-9][0-9]{0,5})\b").expect("valid CWE pattern")
    });
    let mut found = Vec::new();
    for source in [result, rule] {
        let props = &source["properties"];
        for value in [&props["tags"], &props["cwe"]] {
            let texts = value
                .as_array()
                .map_or(std::slice::from_ref(value), Vec::as_slice);
            for text in texts.iter().filter_map(Value::as_str) {
                for cwe in CWE.captures_iter(text) {
                    let cwe = format!("CWE-{}", &cwe[1]);
                    if !found.contains(&cwe) {
                        found.push(cwe);
                    }
                }
            }
        }
    }
    found
}

/// `uri` as a workspace path, or `None` if it names anything else. Reports
/// are attacker-influenced, and agents open the paths they record.
fn sarif_path(uri: &str) -> Option<String> {
    let decoded = unquote(uri).replace('\\', "/");
    let bytes = decoded.as_bytes();
    let is_file = bytes
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"file:"));
    let has_drive = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/";
    let path = if is_file {
        let rest = &decoded[5..];
        match rest.strip_prefix("//") {
            Some(authority) => {
                let host = authority.find('/').unwrap_or(authority.len());
                if host > 0 && !authority[..host].eq_ignore_ascii_case("localhost") {
                    return None;
                }
                &authority[host..]
            }
            None => rest,
        }
    } else if has_drive || decoded.contains("://") {
        return None;
    } else {
        &decoded
    };
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.contains(&"..") || path.bytes().any(|byte| byte.is_ascii_control()) {
        return None;
    }
    if !path.starts_with('/') {
        return Some(parts.join("/"));
    }
    (parts.len() > 1 && parts[0] == "workspace").then(|| format!("/{}", parts.join("/")))
}

/// Locations outside the workspace are skipped and counted in
/// `locations_rejected`.
fn sarif(text: &str) -> Result<ParsedScan, String> {
    let data: Value = serde_json::from_str(text).map_err(|e| format!("sarif parse failed: {e}"))?;
    let mut observations = Vec::new();
    let mut results_processed = 0;
    let mut locations_rejected = 0;
    for run in data["runs"].as_array().into_iter().flatten() {
        if !run.is_object() {
            continue;
        }
        let scanner = fallback(field(&run["tool"]["driver"], "name"), "sarif");
        let rules = sarif_rules(run);
        for result in run["results"].as_array().into_iter().flatten() {
            if !result.is_object() {
                continue;
            }
            results_processed += 1;
            let by_index = result["ruleIndex"]
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .map_or(&Value::Null, |index| &run["tool"]["driver"]["rules"][index]);
            let rule = fallback(
                field(result, "ruleId"),
                &fallback(field(by_index, "id"), "unknown"),
            );
            let definition = rules.get(rule.as_str()).copied().unwrap_or(by_index);
            let severity = sarif_severity(result, definition);
            let cwes = sarif_cwes(result, definition);
            let message = fallback(field(&result["message"], "text"), &rule);
            for loc in result["locations"].as_array().into_iter().flatten() {
                if !loc.is_object() {
                    continue;
                }
                let phys = &loc["physicalLocation"];
                let Some(file) = sarif_path(&field(&phys["artifactLocation"], "uri")) else {
                    locations_rejected += 1;
                    continue;
                };
                let line = phys["region"]["startLine"]
                    .as_i64()
                    .or_else(|| field(&phys["region"], "startLine").parse().ok())
                    .unwrap_or(0);
                let code_key = format!("code_loc::{scanner}::{file}::{line}");
                let vuln_key = format!("vuln::sarif::{scanner}::{rule}::{file}::{line}");
                let mut vulnerability = json!({"kind":"Vulnerability","key":vuln_key,
                    "label":format!("[{scanner}:{rule}] {file}:{line}"),
                    "props":{"scanner":scanner,"rule_id":rule,"severity":severity,"description":message,"file":file,"line":line},
                    "edges_out":[edge(&code_key,"DEFINED_IN",1.0)]});
                if !cwes.is_empty() {
                    vulnerability["props"]["cwe"] = json!(cwes);
                }
                observations.push(vulnerability);
                observations.push(
                    json!({"kind":"CodeLocation","key":code_key,"label":format!("{file}:{line}"),
                    "props":{"file":file,"start_line":line}}),
                );
            }
        }
    }
    let mut summary = json!({"results_processed":results_processed});
    if locations_rejected > 0 {
        summary["locations_rejected"] = json!(locations_rejected);
    }
    if observations.is_empty() {
        summary["ingested"] = json!(0);
    }
    Ok(ParsedScan {
        observations,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(kind: ScannerKind, text: &str) -> ParsedScan {
        parse(kind, text.as_bytes()).unwrap()
    }
    fn node<'a>(result: &'a ParsedScan, kind: &str) -> &'a Value {
        result
            .observations
            .iter()
            .find(|o| o["kind"] == kind)
            .unwrap()
    }

    #[test]
    fn nmap_counts_edges_and_ai_port_dedup() {
        let result = scan(
            ScannerKind::NmapXml,
            r#"<nmaprun><host><status state="up"/><address addr="10.0.0.7" addrtype="ipv4"/><hostnames><hostname name="target.local"/></hostnames><ports><port portid="80" protocol="tcp"><state state="open"/><service name="http" product="nginx" version="1.18"/></port><port portid="11434" protocol="tcp"><state state="open"/><service name="unknown" product="Ollama"/></port><port portid="22"><state state="closed"/></port></ports></host></nmaprun>"#,
        );
        assert_eq!(
            result.summary,
            json!({"hosts":1,"services":2,"entrypoints":1})
        );
        assert_eq!(node(&result, "Host")["key"], "host::10.0.0.7");
        assert_eq!(
            node(&result, "Host")["edges_out"].as_array().unwrap().len(),
            2
        );
        assert!(
            result
                .observations
                .iter()
                .any(|o| o["key"] == "entrypoint::http://target.local:80/")
        );
        assert_eq!(
            result
                .observations
                .iter()
                .filter(|o| o["kind"] == "Technology")
                .count(),
            1
        );
        assert_eq!(node(&result, "Technology")["key"], "ai-runtime:ollama");
        assert_eq!(
            node(&result, "Technology")["props"]["detected_by"],
            "port-catalog"
        );
        assert_eq!(node(&result, "Technology")["props"]["guess"], Value::Null);
    }

    #[test]
    fn nmap_rejects_entities_and_bad_xml() {
        assert!(
            parse(
                ScannerKind::NmapXml,
                br#"<!DOCTYPE nmaprun [<!ENTITY x SYSTEM "file:///etc/passwd">]><nmaprun/>"#
            )
            .is_err()
        );
        assert!(parse(ScannerKind::NmapXml, b"<nmaprun><host>").is_err());
        assert!(
            parse(
                ScannerKind::NmapXml,
                b"<nmaprun><host><address addr=10.0.0.1/></host></nmaprun>"
            )
            .is_err()
        );
        assert_eq!(
            scan(
                ScannerKind::NmapXml,
                "<nmaprun><host><status state=\"down\"/></host></nmaprun>"
            )
            .summary["hosts"],
            0
        );
    }

    #[test]
    fn nmap_requires_one_root_and_only_reads_direct_hosts() {
        let host = r#"<host><address addr="10.0.0.7" addrtype="ipv4"/></host>"#;
        assert!(
            parse(
                ScannerKind::NmapXml,
                format!("<nmaprun>{host}</nmaprun><nmaprun/>").as_bytes()
            )
            .is_err()
        );
        assert!(
            parse(
                ScannerKind::NmapXml,
                format!("<nmaprun>{host}</nmaprun>trailing").as_bytes()
            )
            .is_err()
        );
        assert_eq!(
            scan(
                ScannerKind::NmapXml,
                &format!("<outer><nmaprun>{host}</nmaprun></outer>")
            )
            .summary["hosts"],
            0
        );
        assert_eq!(
            scan(
                ScannerKind::NmapXml,
                &format!("<nmaprun><nested>{host}</nested></nmaprun>")
            )
            .summary["hosts"],
            0
        );
        assert_eq!(
            scan(ScannerKind::NmapXml, &format!("<nmaprun>{host}</nmaprun>")).summary["hosts"],
            1
        );
    }

    #[test]
    fn nuclei_preserves_explicit_url_ports_only() {
        for (target, port) in [
            ("https://target.example:443/path", json!(443)),
            ("https://target.example/path", Value::Null),
            ("http://[::1]:80/path", json!(80)),
            ("http://[::1]/path", Value::Null),
        ] {
            let result = scan(
                ScannerKind::NucleiJsonl,
                &json!({"matched-at":target}).to_string(),
            );
            assert_eq!(
                node(&result, "Entrypoint")["props"]["port"],
                port,
                "{target}"
            );
        }
    }

    #[test]
    fn nuclei_uses_python_url_hostname_for_ipv6_and_unicode() {
        for (target, host, port) in [
            ("https://[::1]:443/path", "::1", json!(443)),
            ("https://[::1]/path", "::1", Value::Null),
            (
                "https://USER:PASS@[2001:DB8::1]:8443/path",
                "2001:db8::1",
                json!(8443),
            ),
            (
                "https://User@BÜCHER.example/path",
                "bücher.example",
                Value::Null,
            ),
        ] {
            let result = scan(
                ScannerKind::NucleiJsonl,
                &json!({"matched-at":target}).to_string(),
            );
            let entrypoint = node(&result, "Entrypoint");
            assert_eq!(entrypoint["props"]["host"], host, "{target}");
            assert_eq!(entrypoint["props"]["port"], port, "{target}");
        }
    }

    #[test]
    fn httpx_url_hostname_fallback_preserves_python_ipv6_keys_and_ports() {
        for (url, host, port) in [
            ("https://[::1]:443/path", "::1", 443),
            ("https://[::1]/path", "::1", 443),
            ("http://USER@[2001:DB8::1]:8080/path", "2001:db8::1", 8080),
            ("https://User@BÜCHER.example/path", "bücher.example", 443),
        ] {
            let result = scan(ScannerKind::HttpxJsonl, &json!({"url":url}).to_string());
            assert_eq!(
                node(&result, "Host")["key"],
                format!("host::{host}"),
                "{url}"
            );
            assert_eq!(
                node(&result, "Service")["key"],
                format!("service::{host}:{port}"),
                "{url}"
            );
            assert_eq!(node(&result, "Entrypoint")["props"]["host"], host, "{url}");
        }
        let provided = scan(
            ScannerKind::HttpxJsonl,
            r#"{"url":"https://[::1]/","host":"[::1]"}"#,
        );
        assert_eq!(node(&provided, "Host")["key"], "host::[::1]");
        let provided_unicode = scan(
            ScannerKind::HttpxJsonl,
            r#"{"url":"https://example.com/","host":"BÜCHER.example"}"#,
        );
        assert_eq!(
            node(&provided_unicode, "Host")["key"],
            "host::bücher.example"
        );
    }

    #[test]
    fn empty_json_containers_use_python_falsey_fallback() {
        let nuclei = scan(
            ScannerKind::NucleiJsonl,
            r#"{"template-id":[],"matched-at":{},"host":"https://target.example"}"#,
        );
        assert_eq!(
            node(&nuclei, "Vulnerability")["key"],
            "vuln::nuclei::unknown-template::https://target.example"
        );
        let httpx = scan(
            ScannerKind::HttpxJsonl,
            r#"{"url":[],"input":"http://target.example"}"#,
        );
        assert_eq!(
            node(&httpx, "Entrypoint")["key"],
            "entrypoint::http://target.example"
        );
    }

    #[test]
    fn nuclei_preserves_valid_lines_and_has_vuln_edge() {
        let result = scan(
            ScannerKind::NucleiJsonl,
            "garbage\n{\"template-id\":\"ssrf-detect\",\"info\":{\"severity\":\"HIGH\",\"tags\":[\"ssrf\"]},\"matched-at\":\"https://target.example.com/api/fetch\"}\n",
        );
        assert_eq!(result.summary, json!({"parsed":1,"skipped":1}));
        assert_eq!(node(&result, "Vulnerability")["props"]["severity"], "high");
        assert_eq!(
            node(&result, "Entrypoint")["edges_out"][0],
            edge(
                "vuln::nuclei::ssrf-detect::https://target.example.com/api/fetch",
                "HAS_VULN",
                0.4
            )
        );
    }

    #[test]
    fn httpx_classifies_path_title_header_with_guess_semantics() {
        let result = scan(
            ScannerKind::HttpxJsonl,
            r#"{"url":"http://10.0.0.5:11434/api/tags","host":"10.0.0.5","status-code":200,"title":"ComfyUI","header":{"x_litellm_version":"1"}}"#,
        );
        assert_eq!(result.summary, json!({"parsed":1,"skipped":0}));
        let techs = result
            .observations
            .iter()
            .filter(|o| o["kind"] == "Technology")
            .collect::<Vec<_>>();
        assert_eq!(techs.len(), 3);
        assert_eq!(techs[0]["key"], "ai-runtime:ollama");
        assert_eq!(techs[0]["props"]["guess"], Value::Null);
        assert_eq!(techs[1]["props"]["guess"], true);
        assert_eq!(techs[2]["props"]["guess"], true);
        assert_eq!(
            node(&result, "Service")["edges_out"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn httpx_skips_404_ai_path_and_missing_url() {
        let result = scan(
            ScannerKind::HttpxJsonl,
            "{\"url\":\"http://h:8080/v1/models\",\"status-code\":404}\n{\"status-code\":200}\n",
        );
        assert_eq!(result.summary, json!({"parsed":2,"skipped":1}));
        assert!(
            !result
                .observations
                .iter()
                .any(|o| o["kind"] == "Technology")
        );
    }

    #[test]
    fn httpx_does_not_normalize_ai_paths() {
        for url in [
            "http://h/v1/./models",
            "http://h/v1/../v1/models",
            "http://h/v1/%2e/models",
        ] {
            let result = scan(
                ScannerKind::HttpxJsonl,
                &format!(r#"{{"url":"{url}","status-code":200}}"#),
            );
            assert!(
                !result
                    .observations
                    .iter()
                    .any(|o| o["kind"] == "Technology"),
                "unexpected AI technology for {url}"
            );
        }
    }

    #[test]
    fn falsey_scanner_fields_and_port_follow_python_fallbacks() {
        let nuclei = scan(
            ScannerKind::NucleiJsonl,
            r#"{"template-id":0,"host":false}"#,
        );
        assert_eq!(
            node(&nuclei, "Vulnerability")["key"],
            "vuln::nuclei::unknown-template::unknown-target"
        );
        let httpx = scan(
            ScannerKind::HttpxJsonl,
            r#"{"url":"https://target.example:8443/","port":0}"#,
        );
        assert_eq!(
            node(&httpx, "Service")["key"],
            "service::target.example:8443"
        );
    }

    /// Shared with the Python importer, which must agree on every case.
    #[test]
    fn sarif_severity_cwe_and_path_match_shared_cases() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../fixtures/sarif_cases.json")).unwrap();
        for case in cases {
            let name = &case["name"];
            let mut finding = case["result"].clone();
            finding["locations"] =
                json!([{"physicalLocation":{"artifactLocation":{"uri":case["uri"]}}}]);
            let report = json!({"runs":[{
                "tool":{"driver":{"name":"tool","rules":case["rules"]}},
                "results":[finding]
            }]});
            let result = scan(ScannerKind::Sarif, &report.to_string());
            if case["expected"].is_null() {
                assert!(result.observations.is_empty(), "{name}");
                assert_eq!(
                    result.summary,
                    json!({"results_processed":1,"locations_rejected":1,"ingested":0}),
                    "{name}"
                );
                continue;
            }
            assert_eq!(result.summary, json!({"results_processed":1}), "{name}");
            let props = &node(&result, "Vulnerability")["props"];
            let mut actual =
                json!({"rule":props["rule_id"],"severity":props["severity"],"file":props["file"]});
            if let Some(cwe) = props.get("cwe") {
                actual["cwe"] = cwe.clone();
            }
            assert_eq!(actual, case["expected"], "{name}");
        }
    }

    #[test]
    fn sarif_preserves_result_and_location_counts() {
        let result = scan(
            ScannerKind::Sarif,
            r#"{"runs":[{"tool":{"driver":{"name":"semgrep"}},"results":[{"ruleId":"sqli","level":"error","message":{"text":"SQL injection"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"app/views.py"},"region":{"startLine":42}}}]}]}]}"#,
        );
        assert_eq!(result.summary, json!({"results_processed":1}));
        assert_eq!(
            node(&result, "Vulnerability")["key"],
            "vuln::sarif::semgrep::sqli::app/views.py::42"
        );
        assert_eq!(node(&result, "Vulnerability")["props"]["severity"], "high");
        assert_eq!(
            node(&result, "Vulnerability")["edges_out"][0],
            edge("code_loc::semgrep::app/views.py::42", "DEFINED_IN", 1.0)
        );
        assert_eq!(node(&result, "CodeLocation")["props"]["start_line"], 42);
        assert_eq!(
            scan(ScannerKind::Sarif, "{\"runs\":[]}").summary,
            json!({"results_processed":0,"ingested":0})
        );
    }
}

#[cfg(test)]
mod api_spec_tests {
    use super::*;

    #[test]
    fn openapi_yaml_preserves_route_and_method_order() {
        let source = b"openapi: 3.0.0\nservers:\n  - url: https://api.example.test/v1\npaths:\n  /z:\n    post:\n      operationId: createZ\n    get:\n      parameters:\n        - name: q\n  /a:\n    get: {}\n";
        let parsed = parse_api_spec("/workspace/spec/openapi.YAML", source).unwrap();
        assert_eq!(parsed.summary, json!({"source":"openapi","operations":3}));
        let labels: Vec<_> = parsed
            .observations
            .iter()
            .map(|item| item["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["POST /z", "GET /z", "GET /a", "openapi.YAML"]);
        assert_eq!(parsed.observations[0]["props"]["operation_id"], "createZ");
        assert_eq!(parsed.observations[1]["props"]["parameter_count"], 1);
        assert_eq!(
            parsed.observations[2]["props"]["base_url"],
            "https://api.example.test/v1"
        );
        assert_eq!(parsed.observations[0]["props"]["requires_roe"], true);
        let hash = format!("{:x}", Sha256::digest(source));
        let key = format!("api-spec::{}", &hash[..16]);
        assert_eq!(parsed.observations[3]["key"], key);
        assert_eq!(
            parsed.observations[3]["edges_out"][0]["to_key"],
            format!("{key}::POST::/z")
        );
        assert_eq!(
            parsed.observations[3]["edges_out"][2]["to_key"],
            format!("{key}::GET::/a")
        );
    }

    #[test]
    fn openapi_json_preserves_input_order_without_global_json_feature() {
        let source = br#"{"openapi":"3.1.0","paths":{"/second":{"post":{},"get":{}},"/first":{"delete":{}}}}"#;
        let parsed = parse_api_spec("api.json", source).unwrap();
        let labels: Vec<_> = parsed.observations[..3]
            .iter()
            .map(|item| item["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["POST /second", "GET /second", "DELETE /first"]);
    }

    #[test]
    fn postman_nested_items_precede_parent_and_keep_raw_urls() {
        let source = br#"{"info":{},"item":[{"item":[{"request":{"url":{"host":["api","example","test"],"path":["v1","./models"]},"method":"get"}}],"request":{"url":"https://api.example.test/parent?a=1","method":"post"}}]}"#;
        let parsed = parse_api_spec("collection.json", source).unwrap();
        assert_eq!(parsed.summary, json!({"source":"postman","operations":2}));
        assert_eq!(parsed.observations[0]["label"], "GET /v1/./models");
        assert_eq!(
            parsed.observations[0]["props"]["base_url"],
            "https://api.example.test/v1/./models"
        );
        assert_eq!(parsed.observations[1]["label"], "POST /parent");
        assert_eq!(
            parsed.observations[1]["props"]["base_url"],
            "https://api.example.test/parent?a=1"
        );
    }

    #[test]
    fn postman_paths_match_python_urlparse_for_relative_queries_and_params() {
        for (raw, expected) in [
            ("/users?return=http://x", "/users"),
            ("{{baseUrl}}/users?next=a:b", "{{baseUrl}}/users"),
            ("/users#x:y", "/users"),
            ("https://h/users;v=1?x=2", "/users"),
            ("https://h/a;b/c;d?x=2", "/a;b/c"),
            ("mailto:x;y", "x;y"),
        ] {
            let source = json!({"info":{},"item":[{"request":{"url":raw}}]}).to_string();
            let parsed = parse_api_spec("postman.json", source.as_bytes()).unwrap();
            assert_eq!(parsed.observations[0]["props"]["path"], expected, "{raw}");
        }
    }

    #[test]
    fn external_refs_are_rejected_before_observations() {
        for external in [
            "https://example.test/x",
            "//example.test/x",
            "mailto:admin@example.test",
        ] {
            let source = format!(
                r##"{{"openapi":"3.0.0","paths":{{"/x":{{"get":{{"schema":{{"$ref":"{external}"}}}}}}}}}}"##
            );
            let error = parse_api_spec("api.json", source.as_bytes()).unwrap_err();
            assert!(error.contains("external $ref is not supported"));
        }
        let local = br##"{"openapi":"3.0.0","paths":{"/x":{"get":{"schema":{"$ref":"#/components/schemas/X"}}}}}"##;
        assert_eq!(
            parse_api_spec("api.json", local).unwrap().summary["operations"],
            1
        );
    }

    #[test]
    fn external_refs_follow_python_urlparse_control_character_cleanup() {
        for external in [
            " https://evil.test/x",
            "\nhttps://evil.test/x",
            "\0https://evil.test/x",
            "ht\ntps://evil.test/x",
            "ht\ttps://evil.test/x",
            "\r\n//evil.test/x",
        ] {
            let source =
                json!({"openapi":"3.0.0","paths":{"/x":{"get":{"$ref":external}}}}).to_string();
            let error = parse_api_spec("api.json", source.as_bytes()).unwrap_err();
            assert!(
                error.contains("external $ref is not supported"),
                "{external:?}: {error}"
            );
        }
        for local in ["///relative/path", "//?query=relative"] {
            let source =
                json!({"openapi":"3.0.0","paths":{"/x":{"get":{"$ref":local}}}}).to_string();
            assert_eq!(
                parse_api_spec("api.json", source.as_bytes())
                    .unwrap()
                    .summary["operations"],
                1,
                "{local:?}"
            );
        }
    }

    #[test]
    fn unsupported_and_empty_documents_do_not_emit_source_file() {
        let unsupported = parse_api_spec("none.json", br#"{"paths":{}}"#).unwrap();
        assert!(unsupported.observations.is_empty());
        assert_eq!(
            unsupported.summary,
            json!({"error":"unsupported API document: expected OpenAPI or Postman collection","operations":0})
        );
        let empty = parse_api_spec("empty.yml", b"openapi: 3.0.0\npaths: {}\n").unwrap();
        assert!(empty.observations.is_empty());
        assert_eq!(
            empty.summary,
            json!({"source":"openapi","operations":0,"records":{"created":0,"merged":0,"edges":0}})
        );
    }

    #[test]
    fn malformed_documents_report_parse_failure() {
        assert!(
            parse_api_spec("api.json", b"[")
                .unwrap_err()
                .starts_with("API document parse failed:")
        );
        assert!(
            parse_api_spec("api.yml", b"- item\n")
                .unwrap_err()
                .contains("API document must be an object")
        );
        assert!(
            parse_api_spec("api.json", &[0xff])
                .unwrap_err()
                .contains("invalid UTF-8")
        );
    }

    #[test]
    fn dotfile_name_has_no_yaml_suffix_like_python_path() {
        let source = br#"{"openapi":"3.0.0","paths":{"/x":{"get":{}}}}"#;
        let parsed = parse_api_spec("/workspace/.yaml", source).unwrap();
        assert_eq!(parsed.summary["operations"], 1);
        assert_eq!(parsed.observations[1]["label"], ".yaml");
    }
}
