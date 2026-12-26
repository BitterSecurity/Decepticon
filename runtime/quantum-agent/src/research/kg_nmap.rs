//! Nmap XML reports as graph nodes.

use std::path::Path;
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use super::kg_recon::{Listener, cve_node, host_node, link_both, service_node};
use super::kg_xml::{self, Element, PARSE_ERROR};
use crate::python_call::Args;
use crate::python_file::{caught, read_bytes};
use crate::python_text::prefix;
use crate::python_tool::strip;
use crate::python_value::int_text;
use crate::reporting::kg::KnowledgeGraph;

static CVE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"CVE-\d{4}-\d{4,}").expect("valid regex"));

const WEB_PORTS: [i64; 11] = [80, 81, 443, 3000, 5000, 7001, 8000, 8008, 8080, 8443, 8888];
/// NSE script ids, or their first letters, that report vulnerabilities.
const NSE_VULN_PREFIXES: [&str; 10] = [
    "vuln",
    "http-vuln-",
    "smb-vuln-",
    "ssl-",
    "sslv2",
    "tls-",
    "ftp-vuln-",
    "rdp-vuln-",
    "rmi-vuln-",
    "cve",
];
const NSE_VULN_EXACT: [&str; 4] = ["vulners", "vulscan", "http-shellshock", "ms-sql-info"];

fn is_vuln_script(id: &str, output: &str) -> bool {
    let id = id.to_lowercase();
    NSE_VULN_EXACT.contains(&id.as_str())
        || NSE_VULN_PREFIXES
            .iter()
            .any(|prefix| id.starts_with(prefix))
        || output.contains("VULNERABLE")
        || CVE_ID.is_match(output)
}

fn script_severity(output: &str) -> &'static str {
    let output = output.to_uppercase();
    [
        ("CRITICAL", "critical"),
        ("HIGH", "high"),
        ("VULNERABLE", "high"),
        ("MEDIUM", "medium"),
        ("LOW", "low"),
    ]
    .into_iter()
    .find(|(marker, _)| output.contains(marker))
    .map_or("medium", |(_, severity)| severity)
}

#[derive(Default)]
struct NmapCounts {
    hosts: usize,
    services: usize,
    entrypoints: usize,
    cpes: usize,
    vulns: usize,
}

struct Nmap<'a> {
    graph: &'a mut KnowledgeGraph,
    scanner: &'a str,
    counts: NmapCounts,
}

struct NmapHost<'a> {
    id: String,
    label: &'a str,
}

impl Nmap<'_> {
    fn host(&mut self, element: &Element) {
        let state = element
            .first(&["status"])
            .and_then(|status| status.attribute("state"));
        if state.is_some_and(|state| state != "up") {
            return;
        }
        let addresses = element.all(&["address"]);
        let address = addresses
            .iter()
            .find(|address| address.attribute("addrtype") == Some("ipv4"))
            .or(addresses.first());
        let Some(ip) = address
            .and_then(|address| address.attribute("addr"))
            .filter(|ip| !ip.is_empty())
        else {
            return;
        };
        let hostname = match element.first(&["hostnames", "hostname"]) {
            Some(hostname) => hostname.attribute("name"),
            None => Some(""),
        };
        let label = hostname.filter(|name| !name.is_empty()).unwrap_or(ip);
        let props = json!({"ip": ip, "hostname": hostname, "source": self.scanner});
        let host = NmapHost {
            id: host_node(self.graph, label, &format!("host::{ip}"), props),
            label,
        };
        self.counts.hosts += 1;
        for port in element.all(&["ports", "port"]) {
            self.port(&host, port);
        }
    }

    fn port(&mut self, host: &NmapHost, element: &Element) {
        let state = element
            .first(&["state"])
            .and_then(|state| state.attribute("state"));
        if state != Some("open") {
            return;
        }
        let Ok(port) = int_text(element.attribute("portid").unwrap_or("0")) else {
            return;
        };
        let protocol = element.attribute("protocol").unwrap_or("tcp");
        let service = self.service(host, element, port, protocol);
        if WEB_PORTS.contains(&port) {
            let entrypoint = self.entrypoint(host.label, port);
            link_both(self.graph, &service, &entrypoint, 0.5);
            self.counts.entrypoints += 1;
        }
        let place = format!("{}:{port}", host.label);
        for script in element.all(&["script"]) {
            self.script(&service, &place, protocol, script);
        }
    }

    fn service(&mut self, host: &NmapHost, element: &Element, port: i64, protocol: &str) -> String {
        let service = element.first(&["service"]);
        let detail = |name: &str, default: &'static str| match service {
            Some(service) => json!(service.attribute(name)),
            None => json!(default),
        };
        let cpes: Vec<_> = service
            .map(|service| service.all(&["cpe"]))
            .unwrap_or_default()
            .into_iter()
            .map(|cpe| strip(&cpe.text))
            .filter(|cpe| !cpe.is_empty())
            .collect();
        let mut props = json!({
            "source": self.scanner,
            "service": detail("name", "unknown"),
            "product": detail("product", ""),
            "version": detail("version", ""),
        });
        if !cpes.is_empty() {
            props["cpe"] = json!(cpes);
        }
        self.counts.services += 1;
        self.counts.cpes += cpes.len();
        let listener = Listener {
            host_id: &host.id,
            host: host.label,
            port,
            protocol: json!(protocol),
        };
        service_node(self.graph, listener, props)
    }

    fn entrypoint(&mut self, host: &str, port: i64) -> String {
        let scheme = if matches!(port, 443 | 8443) {
            "https"
        } else {
            "http"
        };
        let url = if matches!(port, 80 | 443) {
            format!("{scheme}://{host}/")
        } else {
            format!("{scheme}://{host}:{port}/")
        };
        let props = json!({"source": self.scanner, "host": host, "port": port, "scheme": scheme});
        self.graph
            .put("Entrypoint", &url, &format!("entrypoint::{url}"), props)
    }

    fn script(&mut self, service: &str, place: &str, protocol: &str, element: &Element) {
        let id = element.attribute("id").unwrap_or("");
        let output = element.attribute("output").unwrap_or("");
        if !is_vuln_script(id, output) {
            return;
        }
        let scanner = self.scanner;
        let vuln = self.graph.put(
            "Vulnerability",
            &format!("[{scanner}:nse:{id}] {place}"),
            &format!("{scanner}::nse::{id}::{place}/{protocol}"),
            json!({
                "scanner": scanner,
                "rule_id": id,
                "severity": script_severity(output),
                "output": prefix(output, 2000),
            }),
        );
        self.graph.link(service, &vuln, "HAS_VULN", 0.4);
        self.counts.vulns += 1;
        for cve in CVE_ID.find_iter(output) {
            cve_node(self.graph, &vuln, &cve.as_str().to_uppercase(), scanner);
        }
    }
}

fn ingest_nmap(graph: &mut KnowledgeGraph, path: &str, scanner: &str) -> Result<Value, Fail> {
    let root = match read_bytes(Path::new(path)).and_then(|bytes| kg_xml::parse(&bytes)) {
        Ok(root) => root,
        Err(error) => {
            let error = caught(error, &[PARSE_ERROR])?;
            return Ok(json!({"error": format!("failed to parse nmap xml: {error}")}));
        }
    };
    let mut nmap = Nmap {
        graph,
        scanner,
        counts: NmapCounts::default(),
    };
    for host in root.all(&["host"]) {
        nmap.host(host);
    }
    let counts = nmap.counts;
    Ok(json!({
        "ingested": {
            "hosts": counts.hosts,
            "services": counts.services,
            "entrypoints": counts.entrypoints,
            "cpes": counts.cpes,
            "vulns": counts.vulns,
        },
        "stats": graph.ordered_stats(),
    }))
}

fn nmap_step(args: Args) -> Result<Step, Fail> {
    let path = args.required("path")?.to_owned();
    let scanner = args.text("scanner_hint", "nmap")?.to_owned();
    Step::change(move |graph| ingest_nmap(graph, &path, &scanner))
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![graph_tool(
        store,
        GraphTool {
            name: "kg_ingest_nmap_xml",
            description: r"Ingest Nmap XML output into the knowledge graph.

This creates host/service nodes and adds entrypoint nodes for common web
ports so chain planning can start from externally reachable surfaces.",
            parameters: &[("path", None), ("scanner_hint", Some(json!("nmap")))],
            degrades: true,
            prepare: nmap_step,
        },
    )]
}

/// The nmap ingester on the engagement graph. No role registers it.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn nmap_reports_match_recorded_python_calls() {
        assert_replays("kg_nmap", tools_with_store).await;
        assert_runs_in_graph("kg_nmap", tools_with_store).await;
    }
}
