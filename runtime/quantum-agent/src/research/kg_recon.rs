//! Line-based recon reports (nuclei, subfinder, httpx) as graph nodes.

use quantum_agent_harness::prelude::{Fail, ToolRef};
use serde_json::{Map, Value, json};

use super::kg_graph::{GraphTool, Prepare, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_file::{python_path, read_text};
use crate::python_json::loads;
use crate::python_text::splitlines;
use crate::python_tool::{object, strip};
use crate::python_url::SplitUrl;
use crate::python_value::{
    first_given, given, int, list_or_empty, or_null, string, text, text_or_empty,
};
use crate::reporting::kg::KnowledgeGraph;

// ── Shared nodes ────────────────────────────────────────────────────────────

/// A JSON object with `extra` added to it.
fn with(mut props: Value, extra: Value) -> Value {
    if let (Value::Object(props), Value::Object(extra)) = (&mut props, extra) {
        props.extend(extra);
    }
    props
}

pub(super) fn host_node(
    graph: &mut KnowledgeGraph,
    label: &str,
    key: &str,
    props: Value,
) -> String {
    graph.put("Host", label, key, props)
}

/// Where a service listens.
pub(super) struct Listener<'a> {
    pub host_id: &'a str,
    pub host: &'a str,
    pub port: i64,
    pub protocol: Value,
}

pub(super) fn service_node(graph: &mut KnowledgeGraph, listener: Listener, props: Value) -> String {
    let Listener {
        host_id,
        host,
        port,
        protocol,
    } = listener;
    let label = format!("{host}:{port}/{}", text(&protocol));
    let place = json!({"host": host, "port": port, "protocol": protocol});
    let service = graph.put(
        "Service",
        &label,
        &format!("service::{label}"),
        with(place, props),
    );
    graph.link(host_id, &service, "EXPOSES", 0.6);
    graph.link(&service, host_id, "HOSTS", 0.6);
    service
}

/// Links two nodes both ways, as the ingesters do for a surface and its owner.
pub(super) fn link_both(graph: &mut KnowledgeGraph, outer: &str, inner: &str, weight: f64) {
    graph.link(outer, inner, "EXPOSES", weight);
    graph.link(inner, outer, "HOSTS", weight);
}

pub(super) fn cve_node(graph: &mut KnowledgeGraph, vuln: &str, cve: &str, source: &str) {
    let props = json!({"source": source});
    let node = graph.put("CVE", cve, &format!("cve::{cve}"), props);
    graph.link(vuln, &node, "MAPS_TO", 1.0);
}

// ── Line-based reports ──────────────────────────────────────────────────────

/// Non-empty, stripped lines of a text report.
pub(super) fn report_lines(path: &str) -> Result<Vec<String>, Fail> {
    let text = read_text(&python_path(path))?;
    Ok(splitlines(&text)
        .into_iter()
        .map(|line| strip(line).to_owned())
        .filter(|line| !line.is_empty())
        .collect())
}

/// JSON values of a JSONL report; `None` stands for a line that is not JSON.
pub(super) fn report_rows(path: &str) -> Result<Vec<Option<Value>>, Fail> {
    let mut rows = Vec::new();
    for line in report_lines(path)? {
        rows.push(match loads(&line) {
            Ok(row) => Some(row),
            Err(error) if error.is_decode_error() => None,
            Err(error) => return Err(error.into()),
        });
    }
    Ok(rows)
}

/// The `file not found` reply every file-based ingester starts with.
pub(super) fn missing_file(path: &str) -> Option<Result<Step, Fail>> {
    (!python_path(path).exists()).then(|| Step::error(format!("file not found: {path}")))
}

// ── nuclei ──────────────────────────────────────────────────────────────────

fn nuclei_severity(value: Option<&Value>) -> Result<&'static str, Fail> {
    let Some(value) = value else {
        return Ok("medium");
    };
    Ok(
        match strip(string(value, "strip")?).to_lowercase().as_str() {
            "critical" => "critical",
            "high" => "high",
            "low" => "low",
            "info" | "informational" => "info",
            _ => "medium",
        },
    )
}

fn nuclei_target(graph: &mut KnowledgeGraph, target: &str, scanner: &str) -> Result<String, Fail> {
    let url = SplitUrl::parse(target)?;
    if url.scheme.is_empty() || url.netloc.is_empty() {
        let host = target.split(':').next().unwrap_or(target);
        let props = json!({"source": scanner});
        return Ok(host_node(graph, host, &format!("host::{host}"), props));
    }
    let props = json!({"source": scanner});
    let url_node = graph.put("URL", target, &format!("url::{target}"), props);
    let props = json!({
        "source": scanner,
        "scheme": url.scheme,
        "host": url.hostname_or_none(),
        "port": url.port()?,
    });
    let entrypoint = graph.put(
        "Entrypoint",
        target,
        &format!("entrypoint::{target}"),
        props,
    );
    graph.link(&entrypoint, &url_node, "HOSTS", 0.5);
    graph.link(&url_node, &entrypoint, "EXPOSES", 0.5);
    Ok(entrypoint)
}

fn nuclei_cves(info: &Map<String, Value>) -> Vec<String> {
    let Some(Value::Object(classification)) = info.get("classification") else {
        return Vec::new();
    };
    let ids = match classification.get("cve-id") {
        Some(Value::Array(ids)) => ids.as_slice(),
        Some(id @ Value::String(_)) => std::slice::from_ref(id),
        _ => &[],
    };
    ids.iter()
        .filter_map(Value::as_str)
        .map(|id| strip(id).to_uppercase())
        .filter(|id| id.starts_with("CVE-"))
        .collect()
}

fn nuclei_record(graph: &mut KnowledgeGraph, record: &Value, scanner: &str) -> Result<(), Fail> {
    let record = object(record)?;
    let empty = Map::new();
    let info = record
        .get("info")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let severity = nuclei_severity(given(info, "severity"))?;
    let rule = given(record, "template-id").map_or_else(|| "unknown-template".into(), text);
    let target =
        first_given(record, &["matched-at", "host"]).map_or_else(|| "unknown-target".into(), text);
    let vuln = graph.put(
        "Vulnerability",
        &format!("[{scanner}:{rule}] {target}"),
        &format!("{scanner}::{rule}::{target}"),
        json!({
            "scanner": scanner,
            "rule_id": rule,
            "severity": severity,
            "type": record.get("type"),
            "matcher_name": record.get("matcher-name"),
            "message": given(record, "matched-at").cloned().unwrap_or_else(|| json!(target)),
            "tags": list_or_empty(info.get("tags")),
        }),
    );
    let place = nuclei_target(graph, &target, scanner)?;
    graph.link(&place, &vuln, "HAS_VULN", 0.4);
    for cve in nuclei_cves(info) {
        cve_node(graph, &vuln, &cve, scanner);
    }
    Ok(())
}

fn nuclei_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let scanner = args.text("scanner_hint", "nuclei")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let rows = report_rows(&path)?;
        let records: Vec<_> = rows.iter().flatten().collect();
        for record in &records {
            nuclei_record(graph, record, &scanner)?;
        }
        Ok(json!({
            "parsed": records.len(),
            "skipped": rows.len() - records.len(),
            "stats": graph.ordered_stats(),
        }))
    })
}

// ── subfinder ───────────────────────────────────────────────────────────────

fn subfinder_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let root = strip(args.text("root_domain", "")?).to_lowercase();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let (mut domains, mut entrypoints) = (0, 0);
        for line in report_lines(&path)? {
            let domain = line.to_lowercase();
            let domain = domain.trim_end_matches('.');
            if domain.is_empty() || domain.contains(' ') || !domain.ends_with(&root) {
                continue;
            }
            let root = (!root.is_empty()).then_some(&root);
            let props = json!({"source": "subfinder", "root_domain": root});
            let host = host_node(graph, domain, &format!("host::{domain}"), props);
            domains += 1;
            for scheme in ["https", "http"] {
                let url = format!("{scheme}://{domain}/");
                let props = json!({"source": "subfinder", "host": domain, "scheme": scheme});
                let entrypoint =
                    graph.put("Entrypoint", &url, &format!("entrypoint::{url}"), props);
                link_both(graph, &host, &entrypoint, 0.5);
                entrypoints += 1;
            }
        }
        Ok(json!({
            "domains_added": domains,
            "entrypoints_added": entrypoints,
            "stats": graph.ordered_stats(),
        }))
    })
}

// ── httpx ───────────────────────────────────────────────────────────────────

struct HttpxRow<'a> {
    url: &'a str,
    host: String,
    port: i64,
    scheme: String,
    fields: &'a Map<String, Value>,
}

impl<'a> HttpxRow<'a> {
    /// `None` when the row names no host.
    fn read(url: &'a str, fields: &'a Map<String, Value>) -> Result<Option<Self>, Fail> {
        let parsed = SplitUrl::parse(url)?;
        let host = match (given(fields, "host"), parsed.hostname_or_none()) {
            (Some(host), _) => text(host),
            (None, Some(host)) => host,
            (None, None) => text_or_empty(given(fields, "input")),
        };
        let host = strip(&host).to_lowercase();
        if host.is_empty() {
            return Ok(None);
        }
        let https = parsed.scheme == "https";
        let stated = match given(fields, "port") {
            Some(port) => int(port).ok(),
            None => parsed.port()?.map(i64::from),
        };
        let port = stated.unwrap_or(if https { 443 } else { 80 });
        let scheme = match (parsed.scheme.is_empty(), port) {
            (false, _) => parsed.scheme,
            (true, 443 | 8443) => "https".into(),
            (true, _) => "http".into(),
        };
        Ok(Some(Self {
            url,
            host,
            port,
            scheme,
            fields,
        }))
    }

    fn field(&self, name: &str) -> Value {
        or_null(self.fields.get(name))
    }

    fn page_props(&self, scanner: &str) -> Value {
        json!({
            "source": scanner,
            "status_code": self.field("status-code"),
            "title": self.field("title"),
            "webserver": self.field("webserver"),
            "technologies": list_or_empty(self.fields.get("tech")),
        })
    }

    fn service(&self, graph: &mut KnowledgeGraph, host_id: &str, scanner: &str) -> String {
        let listener = Listener {
            host_id,
            host: &self.host,
            port: self.port,
            protocol: json!("tcp"),
        };
        let props = json!({
            "source": scanner,
            "service": "http",
            "scheme": self.scheme,
            "status_code": self.field("status-code"),
            "webserver": self.field("webserver"),
            "technologies": list_or_empty(self.fields.get("tech")),
        });
        service_node(graph, listener, props)
    }

    fn add(&self, graph: &mut KnowledgeGraph, scanner: &str) {
        let Self {
            url,
            host,
            port,
            scheme,
            ..
        } = self;
        let props = json!({"source": scanner});
        let host_id = host_node(graph, host, &format!("host::{host}"), props);
        let service = self.service(graph, &host_id, scanner);
        let place = json!({"host": host, "scheme": scheme, "port": port});
        let entrypoint = graph.put(
            "Entrypoint",
            url,
            &format!("entrypoint::{url}"),
            with(self.page_props(scanner), place),
        );
        let page = graph.put("URL", url, &format!("url::{url}"), self.page_props(scanner));
        link_both(graph, &host_id, &entrypoint, 0.5);
        link_both(graph, &service, &entrypoint, 0.4);
        link_both(graph, &entrypoint, &page, 0.3);
        let status = self.field("status-code");
        if status.as_i64().is_some_and(|status| status >= 500) {
            let vuln = graph.put(
                "Vulnerability",
                &format!("[{scanner}] unstable endpoint {url}"),
                &format!("{scanner}::http-5xx::{url}"),
                json!({
                    "scanner": scanner,
                    "rule_id": "http-5xx",
                    "severity": "low",
                    "status_code": status,
                }),
            );
            graph.link(&entrypoint, &vuln, "HAS_VULN", 0.7);
        }
    }
}

fn httpx_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let scanner = args.text("scanner_hint", "httpx")?.to_owned();
    if let Some(missing) = missing_file(&path) {
        return missing;
    }
    Step::change(move |graph| {
        let (mut parsed, mut skipped, mut added) = (0, 0, 0);
        for row in report_rows(&path)? {
            let Some(row) = row else {
                skipped += 1;
                continue;
            };
            let fields = object(&row)?;
            let url = text_or_empty(first_given(fields, &["url", "input"]));
            let url = strip(&url);
            if url.is_empty() {
                skipped += 1;
                continue;
            }
            parsed += 1;
            match HttpxRow::read(url, fields)? {
                Some(row) => {
                    row.add(graph, &scanner);
                    added += 1;
                }
                None => skipped += 1,
            }
        }
        Ok(json!({
            "parsed": parsed,
            "skipped": skipped,
            "entrypoints": added,
            "service_links": added,
            "stats": graph.ordered_stats(),
        }))
    })
}

// ── Tools ───────────────────────────────────────────────────────────────────

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    let tool = |name, description: &str, parameters: &[_], prepare: Prepare| {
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
    let hint = |default: &str| [("path", None), ("scanner_hint", Some(json!(default)))];
    vec![
        tool(
            "kg_ingest_nuclei_jsonl",
            r"Ingest Nuclei JSONL output into the knowledge graph.

Expected format is one JSON object per line (`nuclei -jsonl` output).",
            &hint("nuclei"),
            nuclei_step,
        ),
        tool(
            "kg_ingest_subfinder",
            r"Ingest subfinder plaintext output (one subdomain per line).

Creates host nodes and HTTP/HTTPS entrypoints so chain planning can
target internet-exposed surfaces directly.",
            &[("path", None), ("root_domain", Some(json!("")))],
            subfinder_step,
        ),
        tool(
            "kg_ingest_httpx_jsonl",
            "Ingest httpx JSONL output into host/service/entrypoint graph nodes.",
            &hint("httpx"),
            httpx_step,
        ),
    ]
}

/// Recon ingesters on the engagement graph. No role registers them.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn recon_ingest_matches_recorded_python_calls() {
        assert_replays("kg_recon", tools_with_store).await;
        assert_runs_in_graph("kg_recon", tools_with_store).await;
    }
}
