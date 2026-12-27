use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Value, json};

use super::kg::{KnowledgeGraph, Node, load_for_reporting, prop_or_empty, python_json, python_str};

pub fn render_hackerone_markdown(finding: &Node, graph: &KnowledgeGraph) -> String {
    let props = &finding.props;
    let title = prop_or_empty(props, "title")
        .map(python_str)
        .unwrap_or_else(|| finding.label.clone());
    let severity = props
        .get("severity")
        .map(python_str)
        .unwrap_or_else(|| "medium".into());
    let cvss_vector = prop_or_empty(props, "cvss_vector")
        .map(python_str)
        .unwrap_or_default();
    let cvss_score = props.get("cvss_score").and_then(cvss_score_value);
    let summary = prop_or_empty(props, "summary")
        .or_else(|| prop_or_empty(props, "description"))
        .map(python_str)
        .unwrap_or_default();
    let poc = prop_or_empty(props, "poc_command")
        .or_else(|| prop_or_empty(props, "stdout_excerpt"))
        .map(python_str)
        .unwrap_or_default();
    let mut impact = prop_or_empty(props, "impact")
        .map(python_str)
        .unwrap_or_default();
    let remediation = prop_or_empty(props, "remediation")
        .map(python_str)
        .unwrap_or_default();
    let references = python_list(props.get("references"));
    let mut steps = python_list(props.get("steps"));
    if steps.is_empty() && !poc.is_empty() {
        let first = poc.trim().lines().next().unwrap_or("");
        steps.push(format!("Run the PoC: ``{first}``"));
        steps.push("Observe the response matches the success patterns described above.".into());
    }
    if impact.is_empty() {
        impact = default_impact(&severity).into();
    }
    to_markdown(&HackerOneMarkdown {
        title,
        severity,
        cvss_score,
        cvss_vector,
        summary,
        steps,
        impact,
        poc,
        remediation,
        references,
        chain_id: chain_id(finding, graph),
    })
}

struct HackerOneMarkdown {
    title: String,
    severity: String,
    cvss_score: Option<Value>,
    cvss_vector: String,
    summary: String,
    steps: Vec<String>,
    impact: String,
    poc: String,
    remediation: String,
    references: Vec<String>,
    chain_id: Option<String>,
}

fn cvss_score_value(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        _ => None,
    }
}

fn default_impact(severity: &str) -> &'static str {
    match severity {
        "critical" => "Unauthenticated remote compromise of affected component.",
        "high" => "Significant unauthorised access or integrity impact.",
        "medium" => "Limited unauthorised access / information disclosure.",
        "low" => "Minor information disclosure or denial of service.",
        "info" => "Informational; no direct security impact.",
        _ => "See details.",
    }
}

fn chain_id(finding: &Node, graph: &KnowledgeGraph) -> Option<String> {
    for edge in graph.edges.values() {
        if edge.dst == finding.id
            && let Some(src) = graph.nodes.get(&edge.src)
            && src.kind == "chain"
        {
            return Some(src.id.clone());
        }
    }
    None
}

fn to_markdown(report: &HackerOneMarkdown) -> String {
    let mut out = Vec::new();
    out.push(format!("# {}", report.title));
    out.push(String::new());
    out.push(format!("**Severity:** {}", report.severity.to_uppercase()));
    if let Some(score) = &report.cvss_score {
        out.push(format!(
            "**CVSS:** {} ({})",
            super::kg::python_str(score),
            report.cvss_vector
        ));
    }
    out.push(String::new());
    out.push("## Summary".into());
    out.push(pending_or(&report.summary));
    out.push(String::new());
    out.push("## Steps to Reproduce".into());
    if report.steps.is_empty() {
        out.push("_(no steps recorded)_".into());
    } else {
        for (index, step) in report.steps.iter().enumerate() {
            out.push(format!("{}. {step}", index + 1));
        }
    }
    out.push(String::new());
    out.push("## Impact".into());
    out.push(pending_or(&report.impact));
    out.push(String::new());
    out.push("## Proof of Concept".into());
    out.push("```".into());
    out.push(if report.poc.is_empty() {
        "(attach PoC script or request)".into()
    } else {
        report.poc.clone()
    });
    out.push("```".into());
    out.push(String::new());
    out.push("## Remediation".into());
    out.push(pending_or(&report.remediation));
    out.push(String::new());
    if !report.references.is_empty() {
        out.push("## References".into());
        for reference in &report.references {
            out.push(format!("- {reference}"));
        }
        out.push(String::new());
    }
    if let Some(chain_id) = &report.chain_id {
        out.push(format!("_Chain ID: {chain_id}_"));
    }
    format!("{}\n", out.join("\n").trim_end())
}

fn python_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(values)) => values.iter().map(python_str).collect(),
        Some(Value::Object(values)) => values.keys().cloned().collect(),
        Some(Value::String(text)) if !text.is_empty() => text
            .chars()
            .map(|character| character.to_string())
            .collect(),
        Some(value) if super::kg::python_truthy(value) => vec![python_str(value)],
        _ => Vec::new(),
    }
}

fn pending_or(value: &str) -> String {
    if value.is_empty() {
        "_(pending)_".into()
    } else {
        value.to_owned()
    }
}

pub async fn report_hackerone(finding_id: &str, state: &Value) -> Result<String, String> {
    let graph = load_for_reporting(state).await?;
    let Some(node) = graph.nodes.get(finding_id) else {
        return Ok(python_json(
            &json!({"error": format!("no node {finding_id} in graph")}),
        ));
    };
    let markdown = render_hackerone_markdown(node, &graph);
    Ok(python_json(
        &json!({"id": finding_id, "markdown": markdown}),
    ))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "report_hackerone",
        "Render a HackerOne-style markdown report for a finding or vulnerability node.",
        json!({
            "type": "object",
            "properties": {
                "finding_id": {"type": "string"}
            },
            "required": ["finding_id"]
        }),
        |args, runtime: ToolRuntime| async move {
            let finding_id = args.get("finding_id").and_then(Value::as_str).unwrap_or("");
            match report_hackerone(finding_id, &runtime.state).await {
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
    use crate::reporting::kg::tests::{clear_report_env, env_lock};
    use crate::reporting::kg::{Edge, Node};
    use crate::roles;
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use serde_json::{Map, json};

    fn finding(label: &str, props: Map<String, Value>) -> Node {
        Node::make("Finding", label, label, props)
    }

    #[test]
    fn title_uses_props_and_defaults_severity() {
        let mut graph = KnowledgeGraph::default();
        let mut props = Map::new();
        props.insert("title".into(), json!("Props title"));
        let node = finding("Label title", props);
        graph.nodes.insert(node.id.clone(), node.clone());
        let md = render_hackerone_markdown(&node, &graph);
        assert!(md.starts_with("# Props title\n"));
        assert!(md.contains("**Severity:** MEDIUM"));
    }

    #[test]
    fn integer_cvss_score_keeps_python_digits() {
        let mut graph = KnowledgeGraph::default();
        let mut props = Map::new();
        props.insert("title".into(), json!("T"));
        props.insert("severity".into(), json!("high"));
        props.insert("cvss_score".into(), json!(9));
        props.insert("cvss_vector".into(), json!("CVSS:3.1/AV:N"));
        let node = finding("F", props);
        graph.nodes.insert(node.id.clone(), node.clone());
        let md = render_hackerone_markdown(&node, &graph);
        assert!(md.contains("**CVSS:** 9 (CVSS:3.1/AV:N)"));
        assert!(!md.contains("**CVSS:** 9.0"));
    }

    #[test]
    fn float_cvss_score_keeps_trailing_zero() {
        let mut graph = KnowledgeGraph::default();
        let mut props = Map::new();
        props.insert("title".into(), json!("T"));
        props.insert("severity".into(), json!("high"));
        props.insert("cvss_score".into(), json!(7.0));
        props.insert("cvss_vector".into(), json!("CVSS:3.1/AV:N"));
        let node = finding("F", props);
        graph.nodes.insert(node.id.clone(), node.clone());
        let md = render_hackerone_markdown(&node, &graph);
        assert!(md.contains("**CVSS:** 7.0 (CVSS:3.1/AV:N)"));
    }

    #[test]
    fn missing_steps_with_poc_use_python_defaults() {
        let mut graph = KnowledgeGraph::default();
        let mut props = Map::new();
        props.insert("severity".into(), json!("high"));
        props.insert("poc_command".into(), json!("curl x\nmore"));
        let node = finding("F", props);
        graph.nodes.insert(node.id.clone(), node.clone());
        let md = render_hackerone_markdown(&node, &graph);
        assert!(md.contains("1. Run the PoC: ``curl x``"));
        assert!(
            md.contains("2. Observe the response matches the success patterns described above.")
        );
        assert!(md.contains("Significant unauthorised access or integrity impact."));
    }

    #[test]
    fn attack_path_neighbor_does_not_emit_chain_id() {
        let mut graph = KnowledgeGraph::default();
        let finding = finding("F", Map::new());
        let path = Node::make("AttackPath", "chain-a", "chain-a", Map::new());
        let edge = Edge::make(&path.id, &finding.id, "STEP", 1.0, Map::new());
        graph.nodes.insert(finding.id.clone(), finding.clone());
        graph.nodes.insert(path.id.clone(), path);
        graph.edges.insert(edge.id.clone(), edge);
        let md = render_hackerone_markdown(&finding, &graph);
        assert!(!md.contains("_Chain ID"));
    }

    #[test]
    fn kind_chain_emits_chain_id() {
        let mut graph = KnowledgeGraph::default();
        let finding = finding("F", Map::new());
        let chain = Node::make("chain", "legacy-chain", "legacy-chain", Map::new());
        let edge = Edge::make(&chain.id, &finding.id, "STEP", 1.0, Map::new());
        graph.nodes.insert(finding.id.clone(), finding.clone());
        graph.nodes.insert(chain.id.clone(), chain.clone());
        graph.edges.insert(edge.id.clone(), edge);
        let md = render_hackerone_markdown(&finding, &graph);
        assert!(md.contains(&format!("_Chain ID: {}_", chain.id)));
    }

    #[tokio::test]
    async fn missing_node_returns_error_json() {
        {
            let _guard = env_lock();
            clear_report_env();
        }
        let payload = report_hackerone("missing", &Value::Null)
            .await
            .expect("json");
        assert_eq!(payload, "{\n  \"error\": \"no node missing in graph\"\n}");
    }

    #[test]
    fn string_steps_and_references_iterate_like_python_list() {
        let mut graph = KnowledgeGraph::default();
        let mut props = Map::new();
        props.insert("title".into(), json!("T"));
        props.insert("steps".into(), json!("ab"));
        props.insert("references".into(), json!("CVE-1"));
        let node = finding("F", props);
        graph.nodes.insert(node.id.clone(), node.clone());
        let md = render_hackerone_markdown(&node, &graph);
        assert!(md.contains("1. a\n2. b\n"));
        assert!(md.contains("- C\n- V\n- E\n- -\n- 1\n"));
    }

    #[test]
    fn lookup_uses_legacy_id_and_edges_keep_computed_ids() {
        let mut graph = KnowledgeGraph::default();
        let mut node = finding("F", Map::new());
        let computed = node.id.clone();
        node.id = "legacyllegacy01".into();
        graph.nodes.insert(node.id.clone(), node);
        let edge = Edge::make("d38b62ff14dd7b00", &computed, "STEP", 1.0, Map::new());
        graph.edges.insert(edge.id.clone(), edge);
        assert!(graph.nodes.get("legacyllegacy01").is_some());
        assert!(graph.nodes.get(&computed).is_none());
        assert_eq!(graph.edges.values().next().expect("edge").dst, computed);
    }

    #[tokio::test]
    async fn configured_unreachable_store_raises() {
        {
            let _guard = env_lock();
            clear_report_env();
            unsafe { std::env::set_var("DECEPTICON_ENGAGEMENT", "eng-ok") };
            unsafe { std::env::set_var("DECEPTICON_NEO4J_URI", "bolt://127.0.0.1:1") };
            unsafe { std::env::set_var("DECEPTICON_NEO4J_USER", "neo4j") };
            unsafe { std::env::set_var("DECEPTICON_NEO4J_PASSWORD", "x") };
        }
        let error = report_hackerone("any", &Value::Null)
            .await
            .expect_err("query failure must raise");
        assert!(!error.is_empty());
        let _guard = env_lock();
        clear_report_env();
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
        panic!("report_hackerone stayed blocked by another reporting env");
    }

    async fn try_invoke_unattached(args: Value) -> Result<String, String> {
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_hackerone",
                        args,
                        "hackerone-1",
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
                json!({"engagement_name": "report-tests", "messages": [{"role": "user", "content": "Write the HackerOne report"}]}),
            )
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = state["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find(|message| {
                    message.get("tool_call_id").and_then(Value::as_str) == Some("hackerone-1")
                })
            })
            .ok_or_else(|| "missing report_hackerone tool message".to_string())?;
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    #[test]
    fn tool_schema_requires_finding_id() {
        let schema = tool();
        assert_eq!(schema.name(), "report_hackerone");
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert!(properties.contains_key("finding_id"));
        assert_eq!(schema.args_schema()["required"], json!(["finding_id"]));
    }

    #[tokio::test]
    async fn unattached_tool_returns_missing_node_json() {
        let payload = invoke_unattached(json!({"finding_id": "missing"})).await;
        assert_eq!(payload, "{\n  \"error\": \"no node missing in graph\"\n}");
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
                names.iter().any(|attached| attached == "report_hackerone"),
                role == "analyst",
                "{role} report_hackerone attachment"
            );
        }
    }
}
