//! Pure parsers for four legacy Python KG scanner-output formats.
//!
//! Callers own artifact access, engagement authorization, and the atomic
//! `kg_record` write. No scanner command or graph connection is opened here.

use std::collections::HashSet;
use std::str::FromStr;

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde_json::{Value, json};
use url::Url;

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

fn sarif(text: &str) -> Result<ParsedScan, String> {
    let data: Value = serde_json::from_str(text).map_err(|e| format!("sarif parse failed: {e}"))?;
    let mut observations = Vec::new();
    let mut results_processed = 0;
    for run in data["runs"].as_array().into_iter().flatten() {
        if !run.is_object() {
            continue;
        }
        let scanner = fallback(field(&run["tool"]["driver"], "name"), "sarif");
        for result in run["results"].as_array().into_iter().flatten() {
            if !result.is_object() {
                continue;
            }
            results_processed += 1;
            let rule = fallback(field(result, "ruleId"), "unknown");
            let level = fallback(field(result, "level"), "warning").to_ascii_lowercase();
            let severity = match level.as_str() {
                "error" => "high",
                "warning" => "medium",
                "note" => "low",
                _ => "info",
            };
            let message = fallback(field(&result["message"], "text"), &rule);
            for loc in result["locations"].as_array().into_iter().flatten() {
                if !loc.is_object() {
                    continue;
                }
                let phys = &loc["physicalLocation"];
                let file = field(&phys["artifactLocation"], "uri");
                let line = phys["region"]["startLine"]
                    .as_i64()
                    .or_else(|| field(&phys["region"], "startLine").parse().ok())
                    .unwrap_or(0);
                let code_key = format!("code_loc::{scanner}::{file}::{line}");
                let vuln_key = format!("vuln::sarif::{scanner}::{rule}::{file}::{line}");
                observations.push(json!({"kind":"Vulnerability","key":vuln_key,
                    "label":format!("[{scanner}:{rule}] {file}:{line}"),
                    "props":{"scanner":scanner,"rule_id":rule,"severity":severity,"description":message,"file":file,"line":line},
                    "edges_out":[edge(&code_key,"DEFINED_IN",1.0)]}));
                observations.push(
                    json!({"kind":"CodeLocation","key":code_key,"label":format!("{file}:{line}"),
                    "props":{"file":file,"start_line":line}}),
                );
            }
        }
    }
    let summary = if observations.is_empty() {
        json!({"results_processed":results_processed,"ingested":0})
    } else {
        json!({"results_processed":results_processed})
    };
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
