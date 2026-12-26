use serde_json::{Value, json};

use super::kg::{
    KnowledgeGraph, chars_prefix, load_for_reporting, prop_or_empty, python_json, python_str,
    python_truthy,
};

const HEADER: [&str; 9] = [
    "title",
    "severity",
    "cwe",
    "url",
    "description",
    "recommendation",
    "poc",
    "cvss_vector",
    "cvss_score",
];

const SEVERITY_ORDER: [&str; 5] = ["info", "low", "medium", "high", "critical"];

pub fn render_bugcrowd_csv(graph: &KnowledgeGraph, min_severity: &str) -> String {
    let min_rank = SEVERITY_ORDER
        .iter()
        .position(|severity| *severity == min_severity)
        .unwrap_or(0);
    let mut rows = vec![csv_row(&HEADER.map(str::to_owned))];
    let mut nodes: Vec<_> = graph.nodes.values().collect();
    nodes.sort_by(|left, right| left.created_at.total_cmp(&right.created_at));
    for node in nodes {
        if node.kind != "Vulnerability" && node.kind != "Finding" {
            continue;
        }
        let severity = node
            .props
            .get("severity")
            .map(python_str)
            .unwrap_or_else(|| "info".into());
        let Some(rank) = SEVERITY_ORDER.iter().position(|item| *item == severity) else {
            continue;
        };
        if rank < min_rank {
            continue;
        }
        rows.push(csv_row(&[
            chars_prefix(&node.label, 240),
            severity,
            cwe_cell(node.props.get("cwe")),
            first_truthy(&node.props, &["url", "file"]),
            chars_prefix(
                &first_truthy(&node.props, &["description", "summary"]),
                2000,
            ),
            node.props
                .get("recommendation")
                .filter(|value| python_truthy(value))
                .map(python_str)
                .unwrap_or_default(),
            chars_prefix(
                &first_truthy(&node.props, &["poc_command", "stdout_excerpt"]),
                2000,
            ),
            node.props
                .get("cvss_vector")
                .filter(|value| python_truthy(value))
                .map(python_str)
                .unwrap_or_default(),
            node.props
                .get("cvss_score")
                .filter(|value| python_truthy(value))
                .map(python_str)
                .unwrap_or_default(),
        ]));
    }
    rows.join("")
}

fn first_truthy(props: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| prop_or_empty(props, key).map(python_str))
        .unwrap_or_default()
}

fn cwe_cell(value: Option<&Value>) -> String {
    match value {
        Some(Value::Array(items)) if !items.is_empty() => {
            items.iter().map(python_str).collect::<Vec<_>>().join(",")
        }
        Some(value) if python_truthy(value) => python_str(value),
        _ => String::new(),
    }
}

fn csv_row(fields: &[String]) -> String {
    let mut line = fields
        .iter()
        .map(|field| csv_field(field))
        .collect::<Vec<_>>()
        .join(",");
    line.push_str("\r\n");
    line
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

pub async fn report_bugcrowd_csv(min_severity: &str) -> Result<String, String> {
    let graph = load_for_reporting().await?;
    let csv = render_bugcrowd_csv(&graph, min_severity);
    let rows = csv.matches('\n').count().saturating_sub(1);
    Ok(python_json(&json!({"rows": rows, "csv": csv})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reporting::kg::Node;
    use serde_json::{Map, json};

    fn vuln(label: &str, severity: &str, created_at: f64, extra: Map<String, Value>) -> Node {
        let mut props = extra;
        props.insert("severity".into(), json!(severity));
        let mut node = Node::make("Vulnerability", label, label, props);
        node.created_at = created_at;
        node
    }

    #[test]
    fn csv_title_uses_label_and_quotes_python_dialect() {
        let mut graph = KnowledgeGraph::default();
        let mut extra = Map::new();
        extra.insert("title".into(), json!("Props title"));
        extra.insert("description".into(), json!("say \"hi\""));
        extra.insert("cwe".into(), json!(["CWE-89"]));
        let node = vuln("comma, title", "high", 1.0, extra);
        graph.nodes.insert(node.id.clone(), node);
        let csv = render_bugcrowd_csv(&graph, "medium");
        assert_eq!(
            csv,
            "title,severity,cwe,url,description,recommendation,poc,cvss_vector,cvss_score\r\n\"comma, title\",high,CWE-89,,\"say \"\"hi\"\"\",,,,\r\n"
        );
        assert!(!csv.contains("Props title"));
    }

    #[test]
    fn default_medium_drops_unknown_severity_and_unknown_min_ranks_as_info() {
        let mut graph = KnowledgeGraph::default();
        for (index, severity) in ["info", "low", "medium", "weird"].iter().enumerate() {
            let node = vuln(&format!("v-{severity}"), severity, index as f64, Map::new());
            graph.nodes.insert(node.id.clone(), node);
        }
        let medium = render_bugcrowd_csv(&graph, "medium");
        assert_eq!(medium.matches('\n').count() - 1, 1);
        let unknown = render_bugcrowd_csv(&graph, "nope");
        assert_eq!(unknown.matches('\n').count() - 1, 3);
    }

    #[test]
    fn rows_sort_by_created_at_and_zero_cvss_is_blank() {
        let mut graph = KnowledgeGraph::default();
        let mut later = Map::new();
        later.insert("cvss_score".into(), json!(0));
        let second = vuln("later", "high", 2.0, later);
        let first = vuln("earlier", "high", 1.0, Map::new());
        graph.nodes.insert(second.id.clone(), second);
        graph.nodes.insert(first.id.clone(), first);
        let csv = render_bugcrowd_csv(&graph, "medium");
        let lines: Vec<_> = csv.split("\r\n").filter(|line| !line.is_empty()).collect();
        assert_eq!(lines[1], "earlier,high,,,,,,,");
        assert_eq!(lines[2], "later,high,,,,,,,");
    }
}
