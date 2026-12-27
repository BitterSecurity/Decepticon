use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Value, json};

use super::kg::{KnowledgeGraph, load_for_reporting, python_json, python_truthy};

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineEvent {
    pub ts: f64,
    pub kind: String,
    pub type_name: String,
    pub label: String,
    pub severity: Option<Value>,
    pub validated: Option<bool>,
}

impl TimelineEvent {
    fn to_json(&self) -> Value {
        json!({
            "ts": self.ts,
            "kind": self.kind,
            "type_name": self.type_name,
            "label": self.label,
            "severity": self.severity,
            "validated": self.validated,
        })
    }
}

pub fn extract_timeline(graph: &KnowledgeGraph) -> Vec<TimelineEvent> {
    let mut events = Vec::new();
    for node in graph.nodes.values() {
        events.push(node_event(node, node.created_at, node.kind.clone()));
        if node.updated_at != 0.0 && node.updated_at - node.created_at > 0.5 {
            events.push(node_event(
                node,
                node.updated_at,
                format!("{}:update", node.kind),
            ));
        }
    }
    for edge in graph.edges.values() {
        events.push(TimelineEvent {
            ts: edge.created_at,
            kind: "edge".into(),
            type_name: edge.kind.clone(),
            label: format!("{}→{}", prefix8(&edge.src), prefix8(&edge.dst)),
            severity: None,
            validated: None,
        });
    }
    events.sort_by(|left, right| left.ts.total_cmp(&right.ts));
    events
}

fn node_event(node: &super::kg::Node, ts: f64, type_name: String) -> TimelineEvent {
    TimelineEvent {
        ts,
        kind: "node".into(),
        type_name,
        label: node.label.clone(),
        severity: node.props.get("severity").cloned(),
        validated: node.props.get("validated").map(python_truthy),
    }
}

fn prefix8(value: &str) -> String {
    value.chars().take(8).collect()
}

pub async fn report_timeline(state: &Value) -> Result<String, String> {
    let graph = load_for_reporting(state).await?;
    let events = extract_timeline(&graph);
    Ok(python_json(&json!({
        "count": events.len(),
        "events": events.iter().map(TimelineEvent::to_json).collect::<Vec<_>>(),
    })))
}

pub fn tool() -> ToolRef {
    tool_fn(
        "report_timeline",
        "Extract a chronological timeline of graph events.",
        json!({
            "type": "object",
            "properties": {}
        }),
        |_args, runtime: ToolRuntime| async move {
            match report_timeline(&runtime.state).await {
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

    #[test]
    fn create_update_and_edge_events_sort_chronologically() {
        let mut graph = KnowledgeGraph::default();
        let mut host = Node::make("Host", "h", "h", Map::new());
        host.created_at = 1.0;
        host.updated_at = 1.0;
        let mut service = Node::make("Service", "s", "s", Map::new());
        service.created_at = 2.0;
        service.updated_at = 3.0;
        let mut edge = Edge::make(&host.id, &service.id, "HOSTS", 1.0, Map::new());
        edge.created_at = 1.5;
        graph.nodes.insert(host.id.clone(), host.clone());
        graph.nodes.insert(service.id.clone(), service.clone());
        graph.edges.insert(edge.id.clone(), edge);
        let events = extract_timeline(&graph);
        assert_eq!(events[0].label, "h");
        assert_eq!(events[1].type_name, "HOSTS");
        assert_eq!(
            events[1].label,
            format!("{}→{}", &host.id[..8], &service.id[..8])
        );
        assert_eq!(events[2].label, "s");
        assert_eq!(events[3].type_name, "Service:update");
        assert!(events.windows(2).all(|pair| pair[0].ts <= pair[1].ts));
    }

    #[test]
    fn half_second_update_is_not_emitted() {
        let mut graph = KnowledgeGraph::default();
        let mut node = Node::make("Finding", "F", "F", Map::new());
        node.created_at = 1.0;
        node.updated_at = 1.5;
        graph.nodes.insert(node.id.clone(), node);
        let events = extract_timeline(&graph);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].type_name, "Finding");
    }

    #[test]
    fn event_json_keeps_python_field_order() {
        let event = TimelineEvent {
            ts: 1.0,
            kind: "node".into(),
            type_name: "Host".into(),
            label: "h".into(),
            severity: None,
            validated: None,
        };
        assert_eq!(
            crate::reporting::kg::python_json(&event.to_json()),
            "{\n  \"ts\": 1.0,\n  \"kind\": \"node\",\n  \"type_name\": \"Host\",\n  \"label\": \"h\",\n  \"severity\": null,\n  \"validated\": null\n}"
        );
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
        panic!("report_timeline stayed blocked by another reporting env");
    }

    async fn try_invoke_unattached(args: Value) -> Result<String, String> {
        let backend: BackendRef = Arc::new(StateBackend);
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "report_timeline",
                        args,
                        "timeline-1",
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
            .invoke(json!({"engagement_name": "report-tests", "messages": [{"role": "user", "content": "Write the timeline"}]}))
            .await
            .map_err(|error| format!("{error:?}"))?
            .value;
        let message = state["messages"]
            .as_array()
            .and_then(|messages| {
                messages.iter().find(|message| {
                    message.get("tool_call_id").and_then(Value::as_str) == Some("timeline-1")
                })
            })
            .ok_or_else(|| "missing report_timeline tool message".to_string())?;
        Ok(untrusted_payload(&messages::content_text(message)))
    }

    fn untrusted_payload(text: &str) -> String {
        text.strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .unwrap_or(text)
            .to_owned()
    }

    #[test]
    fn tool_schema_takes_no_arguments() {
        let schema = tool();
        assert_eq!(schema.name(), "report_timeline");
        let properties = schema.args_schema()["properties"].as_object().unwrap();
        assert!(properties.is_empty());
        assert!(schema.args_schema().get("required").is_none());
    }

    #[tokio::test]
    async fn unattached_tool_returns_empty_timeline_json() {
        let payload = invoke_unattached(json!({})).await;
        assert_eq!(payload, "{\n  \"count\": 0,\n  \"events\": []\n}");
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
                names.iter().any(|attached| attached == "report_timeline"),
                role == "analyst",
                "{role} report_timeline attachment"
            );
        }
    }
}
