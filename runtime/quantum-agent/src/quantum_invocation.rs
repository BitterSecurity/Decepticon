#[cfg(test)]
mod tests {
    use super::{ProjectedEvent, project_event};
    use quantum_agent_harness::quantum_agent::pregel::Event;
    use serde_json::json;

    #[test]
    fn projection_discards_raw_canaries_and_preserves_subgraph_fifo() {
        let canary = "TOP-SECRET-CANARY";
        let events = [
            Event::Interrupt(vec![json!({"private": canary}).into()]),
            Event::Sub {
                ns: vec!["worker".into()],
                event: Box::new(Event::Tools(Box::new(json!({
                    "event": "tool-started",
                    "tool_call_id": "call-7",
                    "tool_name": "lookup",
                    "input": canary,
                    "output": canary,
                    "error": canary,
                    "delta": canary,
                })))),
            },
            Event::Custom(json!({"custom": canary}).into()),
        ];
        let projected = events
            .into_iter()
            .flat_map(project_event)
            .collect::<Vec<_>>();

        assert!(matches!(
            projected.as_slice(),
            [
                ProjectedEvent::Interrupted { count: 1, .. },
                ProjectedEvent::ToolLifecycle {
                    namespace,
                    tool_name: Some(tool_name),
                    ..
                }
            ] if namespace == &["worker"] && tool_name == "lookup"
        ));
        let encoded = serde_json::to_string(&format!("{projected:?}")).unwrap();
        assert!(!encoded.contains(canary));
    }
}
