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

pub async fn report_timeline() -> Result<String, String> {
    let graph = load_for_reporting().await?;
    let events = extract_timeline(&graph);
    Ok(python_json(&json!({
        "count": events.len(),
        "events": events.iter().map(TimelineEvent::to_json).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reporting::kg::{Edge, Node};
    use serde_json::Map;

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
}
