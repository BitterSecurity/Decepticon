//! Hosts, services and pages that Kali tools report, as graph nodes.

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Prepare, Step, Store, graph_tool, neo4j_store};
use super::kg_recon::{Listener, host_node, link_both, missing_file, report_rows, service_node};
use crate::python_call::Args;
use crate::python_file::{caught, python_path, read_text};
use crate::python_json::loads;
use crate::python_text::splitlines;
use crate::python_tool::{object, strip};
use crate::python_url::SplitUrl;
use crate::python_value::{
    first_given, given, int, iterate, iterate_or_empty, list_or_empty, string, text, text_or_empty,
};
use crate::reporting::kg::KnowledgeGraph;

const JSON_ERROR: &str = "JSONDecodeError";

// ── dnsx ────────────────────────────────────────────────────────────────────

fn dnsx_record(graph: &mut KnowledgeGraph, row: &Map<String, Value>) -> bool {
    let name = text_or_empty(first_given(row, &["host", "name"]));
    let name = strip(&name).to_lowercase();
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        return false;
    }
    let props = json!({
        "source": "dnsx",
        "a_records": list_or_empty(row.get("a")),
        "aaaa_records": list_or_empty(row.get("aaaa")),
        "cname_records": list_or_empty(row.get("cname")),
    });
    let host = host_node(graph, name, &format!("host::{name}"), props);
    let aliases = row.get("cname").and_then(Value::as_array);
    for target in aliases.into_iter().flatten() {
        let target = text(target).to_lowercase();
        let target = target.trim_end_matches('.');
        if target.is_empty() {
            continue;
        }
        let props = json!({"source": "dnsx-cname"});
        let alias = host_node(graph, target, &format!("host::{target}"), props);
        let key = format!("cname::{name}->{target}");
        graph.link_keyed(&host, &alias, "EXPOSES", 0.5, &key);
        let key = format!("cname-rev::{target}->{name}");
        graph.link_keyed(&alias, &host, "HOSTS", 0.5, &key);
    }
    true
}

fn dnsx_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let mut hosts = 0;
        for row in report_rows(&path)?.iter().flatten() {
            hosts += usize::from(dnsx_record(graph, object(row)?));
        }
        Ok(json!({"hosts_added": hosts, "stats": graph.ordered_stats()}))
    })
}

// ── Crawled and fuzzed pages ────────────────────────────────────────────────

/// Python `urlparse(value)`, which accepts text only.
fn parse_url(value: &Value) -> Result<(&str, SplitUrl), Fail> {
    let url = string(value, "decode")?;
    Ok((url, SplitUrl::parse(url)?))
}

/// Links a host, its entrypoint and the page behind it.
fn link_page(graph: &mut KnowledgeGraph, host: Option<&str>, page: &str, entrypoint: &str) {
    if let Some(host) = host {
        link_both(graph, host, page, 0.5);
        link_both(graph, host, entrypoint, 0.4);
    }
    link_both(graph, entrypoint, page, 0.3);
}

/// Python `row.get(name) or row.get("request", {}).get(name)`.
fn katana_field<'a>(row: &'a Map<String, Value>, name: &str) -> Result<Option<&'a Value>, Fail> {
    if let Some(value) = given(row, name) {
        return Ok(Some(value));
    }
    match row.get("request") {
        Some(request) => Ok(given(object(request)?, name)),
        None => Ok(None),
    }
}

fn katana_record(graph: &mut KnowledgeGraph, row: &Map<String, Value>) -> Result<bool, Fail> {
    let Some(endpoint) = katana_field(row, "endpoint")?.or(given(row, "url")) else {
        return Ok(false);
    };
    let (endpoint, url) = parse_url(endpoint)?;
    let Some(host) = url.hostname_or_none().map(|host| host.to_lowercase()) else {
        return Ok(false);
    };
    let source = json!({"source": "katana"});
    let host_id = host_node(graph, &host, &format!("host::{host}"), source);
    let method = katana_field(row, "method")?
        .cloned()
        .unwrap_or_else(|| json!("GET"));
    let page = graph.put(
        "URL",
        endpoint,
        &format!("url::{endpoint}"),
        json!({"source": "katana", "method": method}),
    );
    let entrypoint = graph.put(
        "Entrypoint",
        endpoint,
        &format!("entrypoint::{endpoint}"),
        json!({"source": "katana", "host": host}),
    );
    link_page(graph, Some(&host_id), &page, &entrypoint);
    Ok(true)
}

fn katana_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let mut urls = 0;
        for row in report_rows(&path)?.iter().flatten() {
            urls += usize::from(katana_record(graph, object(row)?)?);
        }
        Ok(json!({"urls_added": urls, "stats": graph.ordered_stats()}))
    })
}

/// Python `int(row.get(name) or 0)`, 0 when it is not a number.
fn count_field(row: &Map<String, Value>, name: &str) -> i64 {
    given(row, name)
        .and_then(|value| int(value).ok())
        .unwrap_or(0)
}

fn ffuf_record(graph: &mut KnowledgeGraph, row: &Map<String, Value>) -> Result<bool, Fail> {
    let Some(url) = given(row, "url") else {
        return Ok(false);
    };
    let (status, length) = (count_field(row, "status"), count_field(row, "length"));
    let (url, parsed) = parse_url(url)?;
    let host = parsed.hostname().to_lowercase();
    let host_id = (!host.is_empty()).then(|| {
        let source = json!({"source": "ffuf"});
        host_node(graph, &host, &format!("host::{host}"), source)
    });
    let page = graph.put(
        "URL",
        url,
        &format!("url::{url}"),
        json!({"source": "ffuf", "status": status, "length": length}),
    );
    let entrypoint = graph.put(
        "Entrypoint",
        url,
        &format!("entrypoint::{url}"),
        json!({"source": "ffuf", "host": host, "status": status}),
    );
    link_page(graph, host_id.as_deref(), &page, &entrypoint);
    Ok(true)
}

/// A whole JSON report, or the reply that explains why it cannot be read.
pub(super) fn json_report(path: &str, tool: &str) -> Result<Result<Value, Step>, Fail> {
    match read_text(&python_path(path)).and_then(|text| Ok(loads(&text)?)) {
        Ok(report) => Ok(Ok(report)),
        Err(error) => {
            let error = caught(error, &[JSON_ERROR])?;
            Step::error(format!("failed to parse {tool} json: {error}")).map(Err)
        }
    }
}

fn ffuf_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    let report = match json_report(&path, "ffuf")? {
        Ok(report) => report,
        Err(reply) => return Ok(reply),
    };
    let results = given(object(&report)?, "results").cloned();
    Step::change(move |graph| {
        let mut added = 0;
        for row in iterate_or_empty(results.as_ref())? {
            added += usize::from(ffuf_record(graph, object(&row)?)?);
        }
        Ok(json!({
            "urls_added": added,
            "entrypoints_added": added,
            "stats": graph.ordered_stats(),
        }))
    })
}

// ── masscan ─────────────────────────────────────────────────────────────────

fn guess_service(port: i64, protocol: &Value) -> &'static str {
    if protocol != "tcp" {
        return "unknown";
    }
    match port {
        21 => "ftp",
        22 => "ssh",
        23 => "telnet",
        25 => "smtp",
        53 => "dns",
        80 => "http",
        110 => "pop3",
        111 => "rpcbind",
        135 => "msrpc",
        139 => "netbios-ssn",
        143 => "imap",
        443 => "https",
        445 => "microsoft-ds",
        465 => "smtps",
        587 => "submission",
        993 => "imaps",
        995 => "pop3s",
        1433 => "ms-sql-s",
        1521 => "oracle",
        2049 => "nfs",
        3306 => "mysql",
        3389 => "ms-wbt-server",
        5432 => "postgresql",
        5900 => "vnc",
        5985 => "wsman",
        6379 => "redis",
        8000 | 8008 | 8888 => "http-alt",
        8080 => "http-proxy",
        8443 => "https-alt",
        9200 | 9300 => "elasticsearch",
        27017 => "mongod",
        _ => "unknown",
    }
}

/// Reads masscan's array, closing it when masscan left it open, or its JSONL.
fn masscan_entries(raw: &str) -> Result<Vec<Value>, Fail> {
    if raw.starts_with('[') {
        let end = if raw.ends_with(']') { "" } else { "]" };
        let array = format!("{}{end}", raw.trim_end_matches([',', '\n']));
        return iterate(&loads(&array)?);
    }
    splitlines(raw)
        .into_iter()
        .filter(|line| !strip(line).is_empty())
        .map(|line| Ok(loads(line.trim_end_matches(','))?))
        .collect()
}

fn masscan_port(
    graph: &mut KnowledgeGraph,
    host_id: &str,
    host: &str,
    row: &Value,
) -> Result<bool, Fail> {
    let row = object(row)?;
    let Ok(port) = row.get("port").map_or(Ok(0), int) else {
        return Ok(false);
    };
    let open = given(row, "status").is_none_or(|status| status == "open");
    if port == 0 || !open {
        return Ok(false);
    }
    let protocol = row.get("proto").cloned().unwrap_or_else(|| json!("tcp"));
    let info = row.get("service").and_then(Value::as_object);
    let name = match info.and_then(|info| info.get("name")) {
        Some(name) => strip(string(name, "strip")?),
        None => "",
    };
    let name = if name.is_empty() {
        guess_service(port, &protocol)
    } else {
        name
    };
    let mut props = json!({"source": "masscan", "service": name, "product": "", "version": ""});
    if let Some(banner) = info.and_then(|info| given(info, "banner")) {
        props["banner"] = banner.clone();
    }
    let listener = Listener {
        host_id,
        host,
        port,
        protocol,
    };
    service_node(graph, listener, props);
    Ok(true)
}

fn masscan_change(graph: &mut KnowledgeGraph, entries: &[Value]) -> Result<Value, Fail> {
    let (mut hosts, mut services) = (0, 0);
    for entry in entries.iter().filter_map(Value::as_object) {
        let ip = text_or_empty(given(entry, "ip"));
        let ip = strip(&ip);
        if ip.is_empty() {
            continue;
        }
        let props = json!({"ip": ip, "source": "masscan"});
        let host = host_node(graph, ip, &format!("host::{ip}"), props);
        hosts += 1;
        for port in iterate_or_empty(given(entry, "ports"))? {
            services += usize::from(masscan_port(graph, &host, ip, &port)?);
        }
    }
    Ok(json!({
        "hosts_added": hosts,
        "services_added": services,
        "stats": graph.ordered_stats(),
    }))
}

fn masscan_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    let read = || -> Result<Option<Vec<Value>>, Fail> {
        let raw = read_text(&python_path(&path))?;
        let raw = strip(&raw);
        if raw.is_empty() {
            return Ok(None);
        }
        masscan_entries(raw).map(Some)
    };
    match read() {
        Ok(Some(entries)) => Step::change(move |graph| masscan_change(graph, &entries)),
        Ok(None) => Step::error("masscan output empty"),
        Err(error) => {
            let error = caught(error, &[JSON_ERROR])?;
            Step::error(format!("failed to parse masscan json: {error}"))
        }
    }
}

// ── Tools ───────────────────────────────────────────────────────────────────

const DNSX: &str = r"Ingest dnsx JSONL output (one resolution record per line).

Creates host nodes for each resolved name and adds a short note on
the record type (A / AAAA / CNAME) when present.";
const KATANA: &str = "Ingest katana JSONL crawl output as URL / entrypoint nodes.";
const MASSCAN: &str = r"Ingest masscan JSON output into host + service nodes.

Masscan writes a JSON array where each entry has ``ip`` and
``ports: [{port, proto, status}]``. State is usually ``open``.";
const FFUF: &str = r"Ingest ffuf JSON output as URL nodes anchored to a host.

Each hit becomes an ENTRYPOINT/URL pair with the matched status
code recorded as a property.";

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    let tool = |name, description, parameters: &[_], prepare: Prepare| {
        graph_tool(
            store,
            GraphTool {
                name,
                description,
                parameters,
                degrades: true,
                prepare,
            },
        )
    };
    vec![
        tool("kg_ingest_dnsx", DNSX, &[("path", None)], dnsx_step),
        tool("kg_ingest_katana", KATANA, &[("path", None)], katana_step),
        tool(
            "kg_ingest_masscan",
            MASSCAN,
            &[("path", None)],
            masscan_step,
        ),
        tool("kg_ingest_ffuf", FFUF, &[("path", None)], ffuf_step),
    ]
}

/// Ingesters for hosts and pages on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn host_and_page_reports_match_recorded_python_calls() {
        assert_replays("kg_kali", tools_with_store).await;
        assert_runs_in_graph("kg_kali", tools_with_store).await;
    }
}
