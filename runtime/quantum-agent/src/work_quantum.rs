#[cfg(test)]
mod tests {
    use super::{
        SupportedWorkGraph, WorkGraphManifest, WorkQuantumInvokeRequest, WorkQuantumRuntime,
    };
    use crate::quantum_invocation::QuantumInvocationError;
    use serde_json::json;

    #[tokio::test]
    async fn configured_router_runs_exact_pinned_graph_and_redacts_events() {
        let fixture = WorkQuantumRuntime::fake_model_fixture().await;
        let response = fixture.start_over_production_router().await;
        assert_eq!(response.graph_pin, SupportedWorkGraph::WorkV1.pin());
        assert_eq!(response.model_effects, 1);
        assert!(response.events.iter().all(|event| event.is_redacted()));
    }

    #[test]
    fn invoke_request_rejects_client_authority_fields() {
        for forbidden in ["graph", "binding", "workspace_path", "run_opts"] {
            let mut request = json!({
                "request_id": "00000000-0000-4000-8000-000000000001",
                "operation": "start"
            });
            request[forbidden] = json!("client-controlled");
            assert!(serde_json::from_value::<WorkQuantumInvokeRequest>(request).is_err());
        }
    }

    #[test]
    fn manifest_revision_changes_pin_and_unsupported_pin_cannot_dispatch() {
        let supported = SupportedWorkGraph::WorkV1.manifest();
        let changed = WorkGraphManifest {
            tool_contract_revision: "work-tools-v2".into(),
            ..supported.clone()
        };
        assert_ne!(supported.pin().unwrap(), changed.pin().unwrap());
        assert!(matches!(
            SupportedWorkGraph::resolve(&changed.pin().unwrap()),
            Err(QuantumInvocationError::UnsupportedGraphRevision)
        ));
    }

    #[tokio::test]
    async fn second_attach_binding_change_closes_claim_without_effect() {
        let fixture = WorkQuantumRuntime::binding_change_fixture().await;
        let result = fixture.start().await;
        assert!(matches!(result, Err(QuantumInvocationError::RuntimeAuthorization)));
        assert_eq!(fixture.model_effects(), 0);
        assert_eq!(fixture.tool_effects(), 0);
        assert!(fixture.claim_closed_before_dispatch().await);
    }

    #[tokio::test]
    async fn http_and_local_routes_share_runtime_and_request_digest() {
        let fixture = WorkQuantumRuntime::shared_router_fixture().await;
        let http = fixture.start_over_http().await;
        let local = fixture.start_over_local().await;
        assert_eq!(http.run_id, local.run_id);
        assert_eq!(http.request_digest, local.request_digest);
        assert_eq!(fixture.owner_count(), 1);
    }
}
