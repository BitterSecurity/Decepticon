use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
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

pub async fn report_bugcrowd_csv(min_severity: &str, state: &Value) -> Result<String, String> {
    let graph = load_for_reporting(state).await?;
    let csv = render_bugcrowd_csv(&graph, min_severity);
    let rows = csv.matches('\n').count().saturating_sub(1);
    Ok(python_json(&json!({"rows": rows, "csv": csv})))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "report_bugcrowd_csv",
        "Render the current graph as a Bugcrowd CSV submission bundle.",
        json!({
            "type": "object",
            "properties": {
                "min_severity": {"type": "string", "default": "medium"}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let min_severity = args
                .get("min_severity")
                .and_then(Value::as_str)
                .unwrap_or("medium");
            match report_bugcrowd_csv(min_severity, &runtime.state).await {
                Ok(payload) => Ok::<_, Fail>(Value::String(payload)),
                Err(error) => Err(Fail::Py("ValueError", error)),
            }
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::agent::{AgentBuild, build_agent};
    use crate::reporting::kg::Node;
    use crate::reporting::kg::tests::{clear_report_env, env_lock};
    use crate::roles;
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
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

    async fn wait_until_reporting_idle() {
        for _ in 0..300 {
            let busy = {
                let _guard = env_lock();
                crate::reporting::kg::active_engagement().is_some()
            };
            if !busy {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let _guard = env_lock();
        clear_report_env();
    }

    async fn invoke_unattached(args: Value) -> String {
        for _ in 0..40 {
            wait_until_reporting_idle().await;
            if let Ok(payload) = try_invoke_unattached(args.clone()).await {
                return payload;
            }
        }
        panic!("report_bugcrowd_csv stayed blocked by another reporting env");
    }

    async fn try_invoke_unattached(args: Value) -> Result<String, String> {
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_bugcrowd_csv",
                        args,
                        "bugcrowd-1",
                    )],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Export the report.".into(),
            backend,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"engagement_name": "report-tests", "messages": [{"role": "user", "content": "Write the Bugcrowd CSV"}]}))
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = state["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find(|message| {
                    message.get("tool_call_id").and_then(Value::as_str) == Some("bugcrowd-1")
                })
            })
            .ok_or_else(|| "missing report_bugcrowd_csv tool message".to_string())?;
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    #[test]
    fn tool_schema_keeps_optional_min_severity() {
        let schema = tool();
        assert_eq!(schema.name(), "report_bugcrowd_csv");
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert_eq!(
            properties["min_severity"],
            json!({"type": "string", "default": "medium"})
        );
        assert!(schema.args_schema().get("required").is_none());
    }

    #[tokio::test]
    async fn unattached_tool_defaults_min_severity_to_medium() {
        let payload = invoke_unattached(json!({})).await;
        assert_eq!(
            payload,
            "{\n  \"rows\": 0,\n  \"csv\": \"title,severity,cwe,url,description,recommendation,poc,cvss_vector,cvss_score\\r\\n\"\n}"
        );
    }

    #[tokio::test]
    async fn unattached_tool_honors_explicit_min_severity() {
        let payload = invoke_unattached(json!({"min_severity": "low"})).await;
        assert_eq!(
            payload,
            "{\n  \"rows\": 0,\n  \"csv\": \"title,severity,cwe,url,description,recommendation,poc,cvss_vector,cvss_score\\r\\n\"\n}"
        );
    }

    #[test]
    fn tools_stay_unattached_on_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit", "finding_reporter"] {
            let names: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            assert_eq!(
                names
                    .iter()
                    .any(|attached| attached == "report_bugcrowd_csv"),
                role == "analyst",
                "{role} report_bugcrowd_csv attachment"
            );
        }
    }
}
