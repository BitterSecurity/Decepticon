use decepticon_quantum_runtime::model_route::resolve;
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn environment(values: &[(&str, String)]) -> impl Fn(&str) -> Option<String> + use<> {
    let values = values
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    move |key| values.get(key).cloned()
}

#[tokio::test]
async fn direct_route_needs_no_proxy_inventory() {
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "private-test-key").unwrap();
    let env = environment(&[
        ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "direct".into()),
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            "http://127.0.0.1:1/v1".into(),
        ),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key.path().display().to_string(),
        ),
        ("DECEPTICON_FORCED_MODEL", "direct/model".into()),
    ]);
    let route = resolve(&env, false).await.unwrap();
    assert_eq!(
        route.assignment("decepticon").unwrap().primary,
        "direct/model"
    );
}

#[tokio::test]
async fn remote_plaintext_is_rejected_before_key_file_access() {
    let env = environment(&[
        ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "direct".into()),
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            "http://203.0.113.1/v1".into(),
        ),
        ("DECEPTICON_QUANTUM_MODEL_KEY_FILE", "/missing/key".into()),
        ("DECEPTICON_FORCED_MODEL", "direct/model".into()),
    ]);
    assert!(
        resolve(&env, false)
            .await
            .err()
            .unwrap()
            .contains("HTTP requires")
    );
}

#[tokio::test]
async fn direct_remote_tls_is_allowed_without_inventory() {
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "private-test-key").unwrap();
    let env = environment(&[
        ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "direct".into()),
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            "https://models.example.test/v1".into(),
        ),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key.path().display().to_string(),
        ),
        ("DECEPTICON_FORCED_MODEL", "direct/model".into()),
    ]);
    assert_eq!(
        resolve(&env, false).await.unwrap().base_url,
        "https://models.example.test/v1"
    );
}

#[tokio::test]
async fn compose_proxy_http_and_healthcheck_inventory_exemption() {
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "private-test-key").unwrap();
    let env = environment(&[
        ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "litellm".into()),
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            "http://litellm:4000/v1".into(),
        ),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key.path().display().to_string(),
        ),
        ("DECEPTICON_FORCED_MODEL", "registered/model".into()),
    ]);
    let route = resolve(&env, true).await.unwrap();
    assert_eq!(
        route.assignment("decepticon").unwrap().primary,
        "registered/model"
    );
}

#[tokio::test]
async fn proxy_rejects_forced_alias_missing_from_authenticated_inventory() {
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "private-test-key").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut chunk = [0u8; 1024];
            let count = socket.read(&mut chunk).await.unwrap();
            assert!(count > 0 && bytes.len() + count <= 4096);
            bytes.extend_from_slice(&chunk[..count]);
        }
        let request = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /v1/models http/1.1"));
        assert!(request.contains("authorization: bearer private-test-key"));
        let body = r#"{"data":[{"id":"registered/model"}]}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let env = environment(&[
        ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "litellm".into()),
        (
            "DECEPTICON_QUANTUM_MODEL_BASE_URL",
            format!("http://{address}/v1"),
        ),
        (
            "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
            key.path().display().to_string(),
        ),
        ("DECEPTICON_FORCED_MODEL", "missing/model".into()),
    ]);
    let error = resolve(&env, false).await.err().unwrap();
    server.await.unwrap();
    assert!(error.contains("not registered"));
    assert!(!error.contains("private-test-key"));
}
