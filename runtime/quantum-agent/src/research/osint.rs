//! Passive host and domain intelligence from Shodan, Censys and ZoomEye, or a
//! mock catalog when no source has credentials. The target is never contacted.

use std::collections::HashSet;

use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::probe_host::{HttpRequest, HttpResponse, ProbeCall, ProbeHost, probe_tool, send};
use super::python_json;
use super::python_text::{get_or, get_true, iterate, reprint_numbers, text_method};
use super::python_url::{encode_query, httpx_url_with_query};
use super::secret_scanner::basic_auth;
use crate::evidence::python_repr_str;
use crate::python_tool::{error_json, object, pretty, python_error, read_json, strip, text_arg};
use crate::sandbox::roe::{matches_domain_glob, python_canonical};

const READ_TIMEOUT: f64 = 15.0;
const CONNECT_TIMEOUT: f64 = 5.0;
const CATEGORIES: [&str; 4] = ["open_ports", "certificates", "dns_records", "banners"];

fn normalize_domain(domain: &str) -> String {
    let target = strip(domain).to_lowercase();
    let target = target.split_once("://").map_or(&*target, |(_, rest)| rest);
    let target = target.split('/').next().unwrap_or("");
    let target = if target.matches(':').count() == 1 {
        target.split(':').next().unwrap_or("")
    } else {
        target
    };
    target.trim_matches('.').to_owned()
}

/// Observations by category, in the order that sources gave them.
#[derive(Default)]
struct Findings([Vec<Value>; 4]);

impl Findings {
    fn add(&mut self, category: &str, item: Value) {
        for (name, items) in CATEGORIES.iter().zip(&mut self.0) {
            if *name == category {
                items.push(item);
                return;
            }
        }
    }

    /// Appends without the items that are already there.
    fn merge(&mut self, category: usize, new: Vec<Value>) -> Result<(), Fail> {
        let items = &mut self.0[category];
        items.extend(new);
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        for item in items.drain(..) {
            let marker =
                python_canonical(&item).map_err(|error| python_error("ValueError", error))?;
            if seen.insert(marker) {
                kept.push(item);
            }
        }
        *items = kept;
        Ok(())
    }

    fn merge_all(&mut self, new: Self) -> Result<(), Fail> {
        (0..).zip(new.0).try_for_each(|(category, items)| {
            if items.is_empty() {
                Ok(())
            } else {
                self.merge(category, items)
            }
        })
    }
}

/// Python `(map.get(key) or {})`, as something to call `.get` on.
fn object_or_empty(map: &Map<String, Value>, key: &str) -> Result<Map<String, Value>, Fail> {
    match get_true(map, key) {
        Some(value) => object(value).cloned(),
        None => Ok(Map::new()),
    }
}

/// Python `for item in map.get(key, [])`.
fn each(map: &Map<String, Value>, key: &str) -> Result<Vec<Value>, Fail> {
    map.get(key).map_or(Ok(vec![]), iterate)
}

fn field(map: &Map<String, Value>, key: &str) -> Value {
    get_or(map, key, Value::Null)
}

/// Python `map.get(first) or map.get(second)`.
fn either(map: &Map<String, Value>, first: &str, second: &str) -> Value {
    get_true(map, first)
        .cloned()
        .unwrap_or_else(|| field(map, second))
}

/// A banner entry, when the source has a banner.
fn banner(
    map: &Map<String, Value>,
    key: &str,
    ip: &Value,
    port: &Value,
    service: Value,
) -> Result<Option<Value>, Fail> {
    let Some(banner) = get_true(map, key) else {
        return Ok(None);
    };
    let text = strip(text_method(banner, "strip")?);
    Ok(Some(
        json!({"ip": ip, "port": port, "service": service, "banner": text}),
    ))
}

fn add_shodan_match(out: &mut Findings, found: &Value) -> Result<(), Fail> {
    let found = object(found)?;
    let port = field(found, "port");
    let ip = either(found, "ip_str", "ip");
    let module = object_or_empty(found, "_shodan")?;
    let service = get_true(&module, "module")
        .cloned()
        .unwrap_or_else(|| field(found, "product"));
    if !port.is_null() {
        let transport = get_or(found, "transport", json!("tcp"));
        out.add("open_ports", json!({"port": port, "transport": transport}));
    }
    if let Some(banner) = banner(found, "data", &ip, &port, service)? {
        out.add("banners", banner);
    }
    let cert = object_or_empty(&object_or_empty(found, "ssl")?, "cert")?;
    if !cert.is_empty() {
        let certificate = json!({
            "subject_cn": field(&object_or_empty(&cert, "subject")?, "CN"),
            "issuer_cn": field(&object_or_empty(&cert, "issuer")?, "CN"),
            "expires": field(&cert, "expires"),
            "fingerprint_sha256": field(&object_or_empty(&cert, "fingerprint")?, "sha256"),
        });
        out.add("certificates", certificate);
    }
    Ok(())
}

fn parse_shodan(hosts: &Value, dns: &Value) -> Result<Findings, Fail> {
    let mut out = Findings::default();
    for found in each(object(hosts)?, "matches")? {
        add_shodan_match(&mut out, &found)?;
    }
    let dns = object(dns)?;
    for record in each(dns, "data")? {
        let record = object(&record)?;
        let name = get_true(record, "subdomain")
            .cloned()
            .unwrap_or_else(|| field(dns, "domain"));
        out.add(
            "dns_records",
            json!({"type": field(record, "type"), "name": name, "value": field(record, "value")}),
        );
    }
    Ok(out)
}

fn common_name(cert: &Map<String, Value>, party: &str) -> Result<Value, Fail> {
    Ok(match field(&object_or_empty(cert, party)?, "common_name") {
        Value::Array(names) => names.into_iter().next().unwrap_or(Value::Null),
        name => name,
    })
}

fn add_censys_service(out: &mut Findings, ip: &Value, service: &Value) -> Result<(), Fail> {
    let service = object(service)?;
    let port = field(service, "port");
    if !port.is_null() {
        let transport = get_or(service, "transport_protocol", json!("TCP"));
        let transport = text_method(&transport, "lower")?.to_lowercase();
        out.add("open_ports", json!({"port": port, "transport": transport}));
    }
    let name = field(service, "service_name");
    if let Some(banner) = banner(service, "banner", ip, &port, name)? {
        out.add("banners", banner);
    }
    let tls = object_or_empty(service, "tls")?;
    let cert = object_or_empty(&object_or_empty(&tls, "certificates")?, "leaf_data")?;
    if !cert.is_empty() {
        let certificate = json!({
            "subject_cn": common_name(&cert, "subject")?,
            "issuer_cn": common_name(&cert, "issuer")?,
            "fingerprint_sha256": field(&cert, "fingerprint_sha256"),
        });
        out.add("certificates", certificate);
    }
    Ok(())
}

fn parse_censys(data: &Value) -> Result<Findings, Fail> {
    let mut out = Findings::default();
    for hit in each(&object_or_empty(object(data)?, "result")?, "hits")? {
        let hit = object(&hit)?;
        let ip = field(hit, "ip");
        for service in each(hit, "services")? {
            add_censys_service(&mut out, &ip, &service)?;
        }
        for name in each(&object_or_empty(hit, "dns")?, "names")? {
            out.add(
                "dns_records",
                json!({"type": "A", "name": name, "value": ip}),
            );
        }
    }
    Ok(out)
}

fn parse_zoomeye(data: &Value) -> Result<Findings, Fail> {
    let mut out = Findings::default();
    for found in each(object(data)?, "matches")? {
        let found = object(&found)?;
        let info = object_or_empty(found, "portinfo")?;
        let port = field(&info, "port");
        let ip = field(found, "ip");
        if !port.is_null() {
            out.add("open_ports", json!({"port": port, "transport": "tcp"}));
        }
        if let Some(banner) = banner(&info, "banner", &ip, &port, field(&info, "service"))? {
            out.add("banners", banner);
        }
        for name in found
            .get("rdns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.add(
                "dns_records",
                json!({"type": "PTR", "name": name, "value": ip}),
            );
        }
    }
    Ok(out)
}

/// Python's text for a byte string that is not UTF-8.
fn decode_error(error: std::str::Utf8Error, bytes: &[u8]) -> String {
    let start = error.valid_up_to();
    let length = error.error_len().unwrap_or(bytes.len() - start);
    let reason = match (error.error_len(), bytes[start]) {
        (None, _) => "unexpected end of data",
        (Some(1), 0x80..=0xc1 | 0xf5..=0xff) => "invalid start byte",
        _ => "invalid continuation byte",
    };
    if length == 1 {
        format!(
            "'utf-8' codec can't decode byte 0x{:02x} in position {start}: {reason}",
            bytes[start]
        )
    } else {
        format!(
            "'utf-8' codec can't decode bytes in position {start}-{}: {reason}",
            start + length - 1
        )
    }
}

/// Python `resp.json()`.
fn read_reply(response: &HttpResponse) -> Result<Value, Fail> {
    let bytes = &response.body;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|error| python_error("UnicodeDecodeError", decode_error(error, bytes)))?;
    python_json::parse(text).map_err(|error| python_error("JSONDecodeError", error))
}

/// httpx puts the whole URL in this text, with the key of a source that takes
/// it as a parameter.
fn status_error(response: &HttpResponse) -> String {
    let status = response.status;
    let kind = match status / 100 {
        1 => "Informational response",
        3 => "Redirect response",
        4 => "Client error",
        5 => "Server error",
        _ => "Invalid status code",
    };
    let location = match response.header("location") {
        Some(location) if matches!(status, 301 | 302 | 303 | 307 | 308) => {
            format!("Redirect location: '{location}'\n")
        }
        _ => String::new(),
    };
    format!(
        "{kind} '{status} {}' for url '{}'\n{location}For more information check: https://developer.mozilla.org/en-US/docs/Web/HTTP/Status/{status}",
        reason_phrase(status),
        response.url
    )
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        413 => "Request Entity Too Large",
        414 => "Request-URI Too Long",
        416 => "Requested Range Not Satisfiable",
        _ => reqwest::StatusCode::from_u16(status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .unwrap_or(""),
    }
}

/// A GET that fails, as `raise_for_status` does, unless the status is 2xx.
async fn fetch(
    host: &dyn ProbeHost,
    url: &str,
    query: &[(&str, &str)],
    header: Option<(&'static str, String)>,
) -> Result<HttpResponse, Fail> {
    let url = httpx_url_with_query(url, Some(&encode_query(query)))
        .map_err(|error| python_error("InvalidURL", error))?;
    let mut request = HttpRequest::new("GET", url, READ_TIMEOUT);
    request.connect_timeout = CONNECT_TIMEOUT;
    request.headers.extend(header);
    let response = send(host, request)
        .await
        .map_err(|error| python_error(error.kind, error.message))?;
    if (200..300).contains(&response.status) {
        Ok(response)
    } else {
        Err(python_error("HTTPStatusError", status_error(&response)))
    }
}

async fn fetch_shodan(host: &dyn ProbeHost, domain: &str) -> Result<Findings, Fail> {
    let key = setting(host, "SHODAN_API_KEY");
    let query = format!("hostname:{domain}");
    let search = "https://api.shodan.io/shodan/host/search";
    let hosts = fetch(host, search, &[("key", &key), ("query", &query)], None).await?;
    let url = format!("https://api.shodan.io/dns/domain/{domain}");
    let dns = fetch(host, &url, &[("key", &key)], None).await?;
    parse_shodan(&read_reply(&hosts)?, &read_reply(&dns)?)
}

async fn fetch_censys(host: &dyn ProbeHost, domain: &str) -> Result<Findings, Fail> {
    let auth = basic_auth(
        &setting(host, "CENSYS_API_ID"),
        &setting(host, "CENSYS_API_SECRET"),
    );
    let reply = fetch(
        host,
        "https://search.censys.io/api/v2/hosts/search",
        &[("q", domain), ("per_page", "25")],
        Some(("authorization", auth)),
    )
    .await?;
    parse_censys(&read_reply(&reply)?)
}

async fn fetch_zoomeye(host: &dyn ProbeHost, domain: &str) -> Result<Findings, Fail> {
    let reply = fetch(
        host,
        "https://api.zoomeye.org/host/search",
        &[("query", &format!("hostname:{domain}"))],
        Some(("api-key", setting(host, "ZOOMEYE_API_KEY"))),
    )
    .await?;
    parse_zoomeye(&read_reply(&reply)?)
}

fn setting(host: &dyn ProbeHost, name: &str) -> String {
    host.env(name).unwrap_or_default()
}

fn available_sources(host: &dyn ProbeHost) -> Vec<&'static str> {
    let has = |name: &str| !setting(host, name).is_empty();
    let mut sources = Vec::new();
    if has("SHODAN_API_KEY") {
        sources.push("shodan");
    }
    if has("CENSYS_API_ID") && has("CENSYS_API_SECRET") {
        sources.push("censys");
    }
    if has("ZOOMEYE_API_KEY") {
        sources.push("zoomeye");
    }
    sources
}

/// The operator's catalog entry for the domain. `None` when there is none or
/// the file cannot be used.
fn catalog_findings(path: &str, domain: &str) -> Result<Option<Findings>, Fail> {
    let Some(mut catalog) = read_json(path.as_ref())? else {
        return Ok(None);
    };
    reprint_numbers(&mut catalog);
    let Some(catalog) = catalog.as_object() else {
        return Ok(None);
    };
    let entry = get_true(catalog, domain).or_else(|| get_true(catalog, "*"));
    let Some(entry) = entry.and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut findings = Findings::default();
    for (at, category) in CATEGORIES.iter().enumerate() {
        if let Some(items) = get_true(entry, category) {
            findings.merge(at, iterate(items)?)?;
        }
    }
    Ok(Some(findings))
}

fn synthetic_findings(domain: &str) -> Findings {
    let digest: String = Sha256::digest(domain.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let port = |port: u16| json!({"port": port, "transport": "tcp"});
    Findings([
        vec![port(22), port(80), port(443)],
        vec![json!({
            "subject_cn": domain,
            "issuer_cn": "Mock CA",
            "expires": "2030-01-01T00:00:00",
            "fingerprint_sha256": digest,
        })],
        vec![
            json!({"type": "A", "name": domain, "value": "192.0.2.1"}),
            json!({"type": "MX", "name": domain, "value": format!("mail.{domain}")}),
        ],
        vec![
            json!({"ip": "192.0.2.1", "port": 22, "service": "ssh", "banner": "SSH-2.0-OpenSSH_8.9"}),
            json!({"ip": "192.0.2.1", "port": 80, "service": "http", "banner": "HTTP/1.1 200 OK\r\nServer: nginx"}),
        ],
    ])
}

fn mock_findings(host: &dyn ProbeHost, domain: &str) -> Result<Findings, Fail> {
    let path = setting(host, "DECEPTICON_OSINT_CATALOG");
    let entry = match strip(&path) {
        "" => None,
        path => catalog_findings(path, domain)?,
    };
    Ok(entry.unwrap_or_else(|| synthetic_findings(domain)))
}

/// Sources that failed do not stop the others; their errors go in the reply.
async fn live_findings(
    host: &dyn ProbeHost,
    domain: &str,
) -> Result<(Findings, Vec<&'static str>, Vec<String>), Fail> {
    let mut findings = Findings::default();
    let (mut used, mut errors) = (Vec::new(), Vec::new());
    for source in available_sources(host) {
        let found = match source {
            "shodan" => fetch_shodan(host, domain).await,
            "censys" => fetch_censys(host, domain).await,
            _ => fetch_zoomeye(host, domain).await,
        };
        match found.and_then(|found| findings.merge_all(found)) {
            Ok(()) => used.push(source),
            // The Python tool does not handle this one.
            Err(error @ Fail::Py("InvalidURL", _)) => return Err(error),
            Err(Fail::Py(_, message)) => errors.push(format!("{source}: {message}")),
            Err(other) => return Err(other),
        }
    }
    Ok((findings, used, errors))
}

async fn osint_enrich(call: &ProbeCall, domain: &str) -> Result<String, Fail> {
    let host = &*call.host;
    let target = normalize_domain(domain);
    if target.is_empty() {
        return Ok(error_json("no domain provided"));
    }
    let scope: Vec<_> = setting(host, "DECEPTICON_OSINT_SCOPE")
        .split(',')
        .map(|pattern| strip(pattern).to_lowercase())
        .filter(|pattern| !pattern.is_empty())
        .collect();
    let in_scope = |pattern: &String| matches_domain_glob(pattern, &target);
    if !scope.is_empty() && !scope.iter().any(in_scope) {
        return Ok(pretty(&json!({
            "domain": target,
            "in_scope": false,
            "error": format!("target {} is out of scope", python_repr_str(&target)),
            "scope_patterns": scope,
        })));
    }
    let (mut findings, mut used, errors) = live_findings(host, &target).await?;
    if used.is_empty() {
        findings.merge_all(mock_findings(host, &target)?)?;
        used.push("mock");
    }
    let mut reply = Map::new();
    reply.insert("domain".into(), json!(target));
    reply.insert("in_scope".into(), json!(true));
    reply.insert("sources".into(), json!(used));
    for (category, items) in CATEGORIES.iter().zip(findings.0) {
        reply.insert((*category).into(), json!(items));
    }
    if !errors.is_empty() {
        reply.insert("errors".into(), json!(errors));
    }
    Ok(pretty(&reply.into()))
}

fn call<'a>(
    _name: &'a str,
    call: &'a ProbeCall,
    args: &'a Map<String, Value>,
) -> Fut<'a, Result<String, Fail>> {
    Box::pin(osint_enrich(call, text_arg(args, "domain", "")))
}

pub fn tools() -> Vec<ToolRef> {
    vec![probe_tool(
        "osint_enrich",
        "Enrich a domain/host with passive OSINT (ports, certs, DNS, banners).\n\nWHEN TO USE: During passive reconnaissance, before any active scanning,\nto learn what third-party indexes (Shodan / Censys / ZoomEye) already\nknow about a target — open ports, TLS certificates, DNS records, and\nservice banners. The lookup is passive: it never touches the target.\n\nLive sources are queried only when their credentials are present\n(``SHODAN_API_KEY``, ``CENSYS_API_ID`` + ``CENSYS_API_SECRET``,\n``ZOOMEYE_API_KEY``). With no credentials configured the tool returns a\ndeterministic local mock catalog so it stays usable offline.\n\nThe target is checked against the engagement target-scope rules\n(``DECEPTICON_OSINT_SCOPE``); an out-of-scope target is refused before\nany network egress. Every call is logged.\n\nArgs:\n    domain: The target domain or host (scheme/path/port are stripped),\n        e.g. ``\"example.com\"`` or ``\"https://api.example.com:443/\"``.\n\nReturns:\n    JSON object with ``domain``, ``in_scope``, ``sources`` (the sources\n    consulted, ``[\"mock\"]`` offline), ``open_ports``, ``certificates``,\n    ``dns_records``, ``banners``, and an ``errors`` list when a live\n    source fails.",
        &[("domain", None)],
        call,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_tool::parity;
    use crate::research::recon_replay as replay;

    const CASES: &str = include_str!("../../fixtures/parity-units/recon_osint.json");

    #[tokio::test]
    async fn enrichments_match_recorded_python_calls() {
        replay::assert_tools_match(CASES, &tools(), call).await;
    }

    #[tokio::test]
    async fn graph_call_reports_a_missing_domain() {
        let args = json!({"domain": " / "});
        let reply = parity::invoke_in_graph(tools(), "osint_enrich", args, None).await;
        assert!(reply.contains("no domain provided"), "{reply}");
    }
}
