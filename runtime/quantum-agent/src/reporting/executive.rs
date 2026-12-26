use super::kg::{KnowledgeGraph, json_markdown, load_for_reporting, python_str, python_truthy};

pub fn render_executive_summary(graph: &KnowledgeGraph, engagement_name: &str) -> String {
    let mut counts = std::collections::BTreeMap::<String, i64>::new();
    for node in graph.by_kind("Vulnerability") {
        let severity = node
            .props
            .get("severity")
            .map(python_str)
            .unwrap_or_else(|| "info".into());
        *counts.entry(severity).or_insert(0) += 1;
    }
    let total: i64 = counts.values().sum();
    let mut lines = vec![
        format!("# {engagement_name} — Executive Summary"),
        String::new(),
        "## Headline".into(),
    ];
    if total == 0 {
        lines.push("No findings recorded in the knowledge graph yet.".into());
    } else {
        lines.push(format!("{total} total findings across the engagement:"));
        for severity in ["critical", "high", "medium", "low", "info"] {
            if let Some(count) = counts.get(severity).copied().filter(|count| *count > 0) {
                lines.push(format!("- **{}**: {count}", severity.to_uppercase()));
            }
        }
    }
    lines.push(String::new());
    let chains = top_chains(graph);
    if !chains.is_empty() {
        lines.push("## Top Critical Chains".into());
        for (label, cost, length) in chains {
            lines.push(format!("- `{label}` — cost {cost:.2}, {length} hops"));
        }
        lines.push(String::new());
    }
    let cves = top_cves(graph);
    if !cves.is_empty() {
        lines.push("## Top CVE Exposure".into());
        for (label, score) in cves {
            lines.push(format!("- {label} (score {score:.2})"));
        }
        lines.push(String::new());
    }
    let validated: Vec<_> = graph
        .by_kind("Vulnerability")
        .into_iter()
        .filter(|node| node.props.get("validated").is_some_and(python_truthy))
        .collect();
    if !validated.is_empty() {
        lines.push(format!("## Validated Findings ({})", validated.len()));
        for node in validated.into_iter().take(15) {
            let severity = node
                .props
                .get("severity")
                .map(python_str)
                .unwrap_or_else(|| "?".into());
            lines.push(format!("- [{}] {}", severity.to_uppercase(), node.label));
        }
        lines.push(String::new());
    }
    lines.push("## Graph Stats".into());
    for (key, value) in graph.stats() {
        lines.push(format!("- {key}: {value}"));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn top_chains(graph: &KnowledgeGraph) -> Vec<(String, f64, i64)> {
    let mut rows = Vec::new();
    for node in graph.by_kind("AttackPath") {
        let cost = python_float(node.props.get("total_cost"), 99.0);
        let length = match node.props.get("length") {
            Some(value) => value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number as i64))
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                .unwrap_or(0),
            None => 0,
        };
        rows.push((node.label.clone(), cost, length));
    }
    rows.sort_by(|left, right| left.1.total_cmp(&right.1));
    rows.truncate(5);
    rows
}

fn top_cves(graph: &KnowledgeGraph) -> Vec<(String, f64)> {
    let mut rows = Vec::new();
    for node in graph.by_kind("CVE") {
        let score = python_float(node.props.get("score"), 0.0);
        rows.push((node.label.clone(), score));
    }
    rows.sort_by(|left, right| right.1.total_cmp(&left.1));
    rows.truncate(5);
    rows
}

fn python_float(value: Option<&serde_json::Value>, default: f64) -> f64 {
    match value {
        None => default,
        Some(serde_json::Value::Number(number)) => number.as_f64().unwrap_or(default),
        Some(serde_json::Value::String(text)) => text.parse().unwrap_or(default),
        Some(serde_json::Value::Bool(true)) => 1.0,
        Some(serde_json::Value::Bool(false)) => 0.0,
        Some(_) => default,
    }
}

pub async fn report_executive(engagement_name: &str) -> Result<String, String> {
    let graph = load_for_reporting().await?;
    Ok(json_markdown(render_executive_summary(
        &graph,
        engagement_name,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reporting::kg::Node;
    use crate::reporting::kg::tests::{clear_report_env, env_lock};
    use serde_json::{Map, json};

    #[test]
    fn empty_graph_says_no_findings() {
        let md = render_executive_summary(&KnowledgeGraph::default(), "Engagement");
        assert!(md.starts_with("# Engagement — Executive Summary\n"));
        assert!(md.contains("No findings recorded in the knowledge graph yet."));
        assert!(md.contains("- edges: 0\n- nodes: 0\n"));
    }

    #[test]
    fn counts_vulnerabilities_and_lists_attack_paths() {
        let mut graph = KnowledgeGraph::default();
        let mut vuln_props = Map::new();
        vuln_props.insert("severity".into(), json!("critical"));
        vuln_props.insert("validated".into(), json!(true));
        let vuln = Node::make("Vulnerability", "sqli", "sqli", vuln_props);
        let finding = Node::make("Finding", "note", "note", Map::new());
        let mut chain_props = Map::new();
        chain_props.insert("total_cost".into(), json!(1.32));
        chain_props.insert("length".into(), json!(4));
        let chain = Node::make("AttackPath", "chain-a", "chain-a", chain_props);
        graph.nodes.insert(vuln.id.clone(), vuln);
        graph.nodes.insert(finding.id.clone(), finding);
        graph.nodes.insert(chain.id.clone(), chain);
        let md = render_executive_summary(&graph, "Acme");
        assert!(md.contains("1 total findings"));
        assert!(md.contains("- **CRITICAL**: 1"));
        assert!(md.contains("`chain-a` — cost 1.32, 4 hops"));
        assert!(md.contains("[CRITICAL] sqli"));
        assert!(!md.contains("- note"));
        assert!(!md.contains("2 total findings"));
    }

    #[test]
    fn string_cost_and_score_use_python_float() {
        let mut graph = KnowledgeGraph::default();
        let mut chain_props = Map::new();
        chain_props.insert("total_cost".into(), json!("1.32"));
        chain_props.insert("length".into(), json!(4));
        let chain = Node::make("AttackPath", "chain-a", "chain-a", chain_props);
        let mut cve_props = Map::new();
        cve_props.insert("score".into(), json!("9.8"));
        let cve = Node::make("CVE", "CVE-1", "CVE-1", cve_props);
        graph.nodes.insert(chain.id.clone(), chain);
        graph.nodes.insert(cve.id.clone(), cve);
        let md = render_executive_summary(&graph, "Acme");
        assert!(md.contains("`chain-a` — cost 1.32, 4 hops"));
        assert!(md.contains("CVE-1 (score 9.80)"));
        assert!(!md.contains("cost 99.00"));
    }

    #[tokio::test]
    async fn wrapper_returns_markdown_json() {
        {
            let _guard = env_lock();
            clear_report_env();
        }
        let payload = report_executive("Engagement").await.expect("json");
        assert!(payload.contains("\"markdown\""));
        assert!(payload.contains("No findings recorded in the knowledge graph yet."));
    }
}
