use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Value, json};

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

pub async fn report_executive(engagement_name: &str, state: &Value) -> Result<String, String> {
    let graph = load_for_reporting(state).await?;
    Ok(json_markdown(render_executive_summary(
        &graph,
        engagement_name,
    )))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "report_executive",
        "Produce an engagement-level executive summary from the graph.",
        json!({
            "type": "object",
            "properties": {
                "engagement_name": {"type": "string", "default": "Engagement"}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            let engagement_name = args
                .get("engagement_name")
                .and_then(Value::as_str)
                .unwrap_or("Engagement");
            match report_executive(engagement_name, &runtime.state).await {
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
        let payload = report_executive("Engagement", &Value::Null)
            .await
            .expect("json");
        assert!(payload.contains("\"markdown\""));
        assert!(payload.contains("No findings recorded in the knowledge graph yet."));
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
        panic!("report_executive stayed blocked by another reporting env");
    }

    async fn try_invoke_unattached(args: Value) -> Result<String, String> {
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_executive",
                        args,
                        "executive-1",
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
            .invoke(
                json!({"engagement_name": "report-tests", "messages": [{"role": "user", "content": "Write the executive summary"}]}),
            )
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = state["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find(|message| {
                    message.get("tool_call_id").and_then(Value::as_str) == Some("executive-1")
                })
            })
            .ok_or_else(|| "missing report_executive tool message".to_string())?;
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    #[test]
    fn tool_schema_keeps_optional_engagement_name() {
        let schema = tool();
        assert_eq!(schema.name(), "report_executive");
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert_eq!(
            properties["engagement_name"],
            json!({"type": "string", "default": "Engagement"})
        );
        assert!(schema.args_schema().get("required").is_none());
    }

    #[tokio::test]
    async fn unattached_tool_defaults_engagement_name() {
        let payload = invoke_unattached(json!({})).await;
        assert_eq!(
            payload,
            crate::reporting::kg::json_markdown(render_executive_summary(
                &KnowledgeGraph::default(),
                "Engagement",
            ))
        );
        assert!(payload.contains("# Engagement — Executive Summary"));
        assert!(payload.contains("No findings recorded in the knowledge graph yet."));
    }

    #[tokio::test]
    async fn unattached_tool_honors_explicit_engagement_name() {
        let payload = invoke_unattached(json!({"engagement_name": "Acme"})).await;
        assert_eq!(
            payload,
            crate::reporting::kg::json_markdown(render_executive_summary(
                &KnowledgeGraph::default(),
                "Acme",
            ))
        );
        assert!(payload.contains("# Acme — Executive Summary"));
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
                names.iter().any(|attached| attached == "report_executive"),
                role == "analyst",
                "{role} report_executive attachment"
            );
        }
    }
}
