use decepticon_quantum_runtime::operator_api;
use serde_json::json;

#[tokio::test]
async fn role_purpose_route_matches_the_existing_client_contract() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, operator_api::routes()).await.unwrap();
    });
    let client = reqwest::Client::new();

    for (role, purpose) in [
        ("soundwave", "planning"),
        ("blue_cell", "observation"),
        ("recon", "execution"),
        ("autohunt", "execution"),
        ("unknown-plugin", "execution"),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "role {role}");
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"role": role, "purpose": purpose})
        );
    }

    for role in [
        "not%20valid".to_owned(),
        "a".repeat(129),
        "%C3%A9".to_owned(),
    ] {
        let response = client
            .get(format!("http://{address}/_decepticon/roles/{role}/purpose"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    }
    server.abort();
}
