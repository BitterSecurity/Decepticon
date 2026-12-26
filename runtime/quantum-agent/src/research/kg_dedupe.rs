//! A report of findings that likely describe the same bug.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use quantum_agent_harness::prelude::{Fail, ToolRef};
use regex::Regex;
use serde_json::{Value, json};

use super::kg_graph::{GraphTool, Step, Store, graph_tool, neo4j_store};
use crate::python_call::Args;
use crate::python_tool::strip;
use crate::python_value::{given, or_null, text, text_or_empty};
use crate::reporting::kg::{KnowledgeGraph, Node};

const HOST_PROPS: [&str; 4] = ["host", "hostname", "target", "ip"];
const ENDPOINT_PROPS: [&str; 5] = ["endpoint", "url", "matched_at", "message", "file"];

static CWE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)cwe[-_ ]?([0-9]+)").expect("valid regex"));
static SCHEME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9+.\-]*://").expect("valid regex"));

/// What two findings are compared by.
struct Signature<'a> {
    node: &'a Node,
    host: String,
    endpoint: String,
    cwes: BTreeSet<String>,
}

fn first_text(node: &Node, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| node.props.get(*key)?.as_str())
        .map(strip)
        .find(|value| !value.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_default()
}

/// Drops the scheme and `user@`.
fn without_scheme(value: &str) -> &str {
    let value = SCHEME
        .find(value)
        .map_or(value, |scheme| &value[scheme.end()..]);
    value.split_once('@').map_or(value, |(_, rest)| rest)
}

fn before<'a>(value: &'a str, separator: &str) -> &'a str {
    value.split(separator).next().unwrap_or(value)
}

/// Drops `:port`, but leaves IPv6 addresses alone.
fn without_port(value: &str) -> &str {
    if value.matches(':').count() == 1 {
        before(value, ":")
    } else {
        value
    }
}

fn normal_host(value: &str) -> String {
    let host = before(before(without_scheme(value), "/"), "?");
    without_port(host).trim_end_matches('.').to_owned()
}

fn normal_endpoint(value: &str) -> String {
    let place = before(before(without_scheme(value), "?"), "#");
    let place = match place.split_once('/') {
        Some((authority, path)) => format!("{}/{path}", without_port(authority)),
        None => without_port(place).to_owned(),
    };
    place.trim_end_matches('/').to_owned()
}

fn cwes(node: &Node) -> BTreeSet<String> {
    let mut texts = match node.props.get("cwe") {
        Some(Value::String(cwe)) => vec![cwe.clone()],
        Some(Value::Array(cwes)) => cwes.iter().map(text).collect(),
        _ => Vec::new(),
    };
    texts.push(node.label.clone());
    texts.push(text_or_empty(given(&node.props, "message")));
    CWE.captures_iter(&texts.join(" "))
        .map(|found| match found[1].trim_start_matches('0') {
            "" => "CWE-0".to_owned(),
            number => format!("CWE-{number}"),
        })
        .collect()
}

impl<'a> Signature<'a> {
    fn of(node: &'a Node) -> Self {
        let mut host = normal_host(&first_text(node, &HOST_PROPS));
        let endpoint = normal_endpoint(&first_text(node, &ENDPOINT_PROPS));
        if host.is_empty() {
            host = normal_host(&endpoint);
        }
        Self {
            node,
            host,
            endpoint,
            cwes: cwes(node),
        }
    }

    fn may_match(&self, other: &Self) -> bool {
        self.node.kind == other.node.kind
            && (!self.cwes.is_disjoint(&other.cwes)
                || (!self.host.is_empty() && self.host == other.host)
                || (!self.endpoint.is_empty() && self.endpoint == other.endpoint))
    }
}

/// Groups of findings linked to each other directly or through others.
fn clusters<'a, 'n>(findings: &'a [Signature<'n>]) -> Vec<Vec<&'a Signature<'n>>> {
    let mut group: Vec<usize> = (0..findings.len()).collect();
    for left in 0..findings.len() {
        for right in left + 1..findings.len() {
            if group[left] != group[right] && findings[left].may_match(&findings[right]) {
                let (from, to) = (group[left], group[right]);
                for member in &mut group {
                    if *member == from {
                        *member = to;
                    }
                }
            }
        }
    }
    let mut members: BTreeMap<usize, Vec<_>> = BTreeMap::new();
    for (finding, group) in findings.iter().zip(group) {
        members.entry(group).or_default().push(finding);
    }
    members.into_values().collect()
}

fn summary(members: &[&Signature]) -> Value {
    let canonical = members[0];
    let listed: Vec<_> = members
        .iter()
        .map(|Signature { node, .. }| {
            json!({
                "id": node.id,
                "kind": node.kind,
                "label": node.label,
                "severity": or_null(node.props.get("severity")),
            })
        })
        .collect();
    json!({
        "canonical_id": canonical.node.id,
        "kind": canonical.node.kind,
        "host": canonical.host,
        "endpoint": canonical.endpoint,
        "cwes": canonical.cwes,
        "size": members.len(),
        "members": listed,
    })
}

fn report(graph: &KnowledgeGraph, threshold: usize) -> Value {
    let findings: Vec<_> = graph
        .nodes
        .values()
        .filter(|node| matches!(node.kind.as_str(), "Finding" | "Vulnerability"))
        .map(Signature::of)
        .collect();
    let mut found = clusters(&findings);
    found.retain(|members| members.len() >= threshold);
    for members in &mut found {
        members.sort_by(|left, right| left.node.id.cmp(&right.node.id));
    }
    found.sort_by_key(|members| (std::cmp::Reverse(members.len()), &members[0].node.id));
    json!({
        "scanned_findings": findings.len(),
        "duplicate_clusters": found.len(),
        "duplicate_nodes": found.iter().map(Vec::len).sum::<usize>(),
        "clusters": found.iter().map(|members| summary(members)).collect::<Vec<_>>(),
    })
}

fn step(args: Args) -> Result<Step, Fail> {
    let threshold = usize::try_from(args.integer("min_cluster_size", 2)?.max(2)).unwrap_or(2);
    // Python saves the unchanged graph back, although the tool only reads.
    Step::change(move |graph| Ok(report(graph, threshold)))
}

fn tools_with_store(store: &Store) -> Vec<ToolRef> {
    vec![graph_tool(
        store,
        GraphTool {
            name: "kg_dedupe_findings",
            description: r"Report likely-duplicate finding/vulnerability clusters (read-only).

WHEN TO USE: Before writing a report, to surface findings that describe
the SAME underlying bug but were recorded as separate nodes by
different agents (recon / exploit / analyst / vulnresearch). Decepticon
already dedups byte-identical writes by node id; this catches semantic
duplicates — same host/endpoint/CWE, different wording.

HOW IT WORKS: walks Finding and Vulnerability nodes and groups them with
a cheap deterministic pre-filter (same kind plus overlapping CWE,
normalized host, or normalized endpoint). It is REPORT-ONLY: no nodes
are deleted or mutated. Merging duplicates is a deliberate follow-up.

Args:
    min_cluster_size: Minimum members for a cluster to be reported
        (default 2; values below 2 are clamped to 2).

Returns:
    JSON with the number of finding nodes scanned, the duplicate
    clusters found, and how many nodes are involved in duplicates.",
            parameters: &[("min_cluster_size", Some(json!(2)))],
            degrades: false,
            prepare: step,
        },
    )]
}

/// The duplicate findings report. No role registers it.
pub fn tools() -> Vec<ToolRef> {
    tools_with_store(&neo4j_store())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::kg_graph::tests::{assert_replays, assert_runs_in_graph};

    #[tokio::test]
    async fn duplicate_report_matches_recorded_python_calls() {
        assert_replays("kg_dedupe", tools_with_store).await;
        assert_runs_in_graph("kg_dedupe", tools_with_store).await;
    }
}
