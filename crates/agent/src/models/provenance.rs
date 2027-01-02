use serde_json::{Map, Value, json};

use crate::{model_route, role_models::Profile};

pub async fn capture_line(env: &impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let route = model_route::resolve(env, false).await?;
    let auth_priority = env("DECEPTICON_AUTH_PRIORITY").unwrap_or_default();
    let profile =
        match Profile::parse(&env("DECEPTICON_MODEL_PROFILE").unwrap_or_else(|| "eco".into()))? {
            Profile::Eco => "eco",
            Profile::Max => "max",
            Profile::Test => "test",
        };
    let mut assignments = Map::new();
    for (role, assignment) in &route.assignments {
        let mut chain = Vec::with_capacity(1 + assignment.fallbacks.len());
        chain.push(assignment.primary.clone());
        chain.extend(assignment.fallbacks.iter().cloned());
        if chain.iter().any(|model| model.is_empty()) {
            return Err(format!("empty model assignment for role {role}"));
        }
        assignments.insert(role.clone(), json!(chain));
    }
    if assignments.is_empty() {
        return Err("empty model assignment map".into());
    }
    let payload = json!({
        "auth_priority": auth_priority,
        "profile": profile,
        "assignments": Value::Object(assignments),
    });
    Ok(format!("DECEPTICON_PROVENANCE={payload}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn environment(values: &[(&str, String)]) -> impl Fn(&str) -> Option<String> + use<> {
        let values = values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect::<BTreeMap<_, _>>();
        move |key| values.get(key).cloned()
    }

    fn payload(line: &str) -> Value {
        serde_json::from_str(line.strip_prefix("DECEPTICON_PROVENANCE=").unwrap()).unwrap()
    }

    async fn serve_inventory(
        body: &'static str,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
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
        (address, server)
    }

    #[tokio::test]
    async fn direct_forced_model_dumps_every_role_without_calling_a_model() {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "private-test-key").unwrap();
        let env = environment(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_api".into()),
            ("DECEPTICON_MODEL_PROFILE", "max".into()),
            ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "direct".into()),
            (
                "DECEPTICON_QUANTUM_MODEL_BASE_URL",
                "http://127.0.0.1:1/v1".into(),
            ),
            (
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
                key.path().display().to_string(),
            ),
            ("DECEPTICON_QUANTUM_MODEL", "direct/forced".into()),
        ]);
        let line = capture_line(&env).await.unwrap();
        assert!(line.starts_with("DECEPTICON_PROVENANCE="));
        let parsed = payload(&line);
        assert_eq!(parsed["auth_priority"], "openai_api");
        assert_eq!(parsed["profile"], "max");
        assert_eq!(
            parsed["assignments"]["decepticon"],
            json!(["direct/forced"])
        );
        assert!(parsed["assignments"].as_object().unwrap().len() > 1);
        assert!(!parsed.to_string().contains("private-test-key"));
        assert!(!line.contains("private-test-key"));
        assert!(!line.contains(key.path().to_str().unwrap()));
    }

    #[tokio::test]
    async fn litellm_inventory_accepts_registered_forced_model() {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "private-test-key").unwrap();
        let (address, server) = serve_inventory(r#"{"data":[{"id":"openai/gpt-5.5"}]}"#).await;
        let env = environment(&[
            ("DECEPTICON_AUTH_PRIORITY", "openai_api".into()),
            ("DECEPTICON_MODEL_PROFILE", "eco".into()),
            ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "litellm".into()),
            (
                "DECEPTICON_QUANTUM_MODEL_BASE_URL",
                format!("http://{address}/v1"),
            ),
            (
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
                key.path().display().to_string(),
            ),
            ("DECEPTICON_QUANTUM_MODEL", "openai/gpt-5.5".into()),
        ]);
        let parsed = payload(&capture_line(&env).await.unwrap());
        server.await.unwrap();
        assert_eq!(
            parsed["assignments"]["decepticon"],
            json!(["openai/gpt-5.5"])
        );
    }

    #[tokio::test]
    async fn litellm_inventory_omission_changes_role_chains() {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "private-test-key").unwrap();
        let full = concat!(
            r#"{"data":["#,
            r#"{"id":"anthropic/claude-opus-4-8"},"#,
            r#"{"id":"anthropic/claude-sonnet-5"},"#,
            r#"{"id":"anthropic/claude-haiku-4-5"},"#,
            r#"{"id":"openai/gpt-5.5"},"#,
            r#"{"id":"openai/gpt-5.4"},"#,
            r#"{"id":"openai/gpt-5-nano"}"#,
            r#"]}"#
        );
        let without_openai_high = concat!(
            r#"{"data":["#,
            r#"{"id":"anthropic/claude-opus-4-8"},"#,
            r#"{"id":"anthropic/claude-sonnet-5"},"#,
            r#"{"id":"anthropic/claude-haiku-4-5"},"#,
            r#"{"id":"openai/gpt-5.4"},"#,
            r#"{"id":"openai/gpt-5-nano"}"#,
            r#"]}"#
        );
        let (full_address, full_server) = serve_inventory(full).await;
        let full_env = environment(&[
            (
                "DECEPTICON_AUTH_PRIORITY",
                "anthropic_api,openai_api".into(),
            ),
            ("DECEPTICON_MODEL_PROFILE", "eco".into()),
            ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "litellm".into()),
            (
                "DECEPTICON_QUANTUM_MODEL_BASE_URL",
                format!("http://{full_address}/v1"),
            ),
            (
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
                key.path().display().to_string(),
            ),
        ]);
        let full_dump = payload(&capture_line(&full_env).await.unwrap());
        full_server.await.unwrap();
        let (omitted_address, omitted_server) = serve_inventory(without_openai_high).await;
        let omitted_env = environment(&[
            (
                "DECEPTICON_AUTH_PRIORITY",
                "anthropic_api,openai_api".into(),
            ),
            ("DECEPTICON_MODEL_PROFILE", "eco".into()),
            ("DECEPTICON_QUANTUM_MODEL_ROUTE_MODE", "litellm".into()),
            (
                "DECEPTICON_QUANTUM_MODEL_BASE_URL",
                format!("http://{omitted_address}/v1"),
            ),
            (
                "DECEPTICON_QUANTUM_MODEL_KEY_FILE",
                key.path().display().to_string(),
            ),
        ]);
        let omitted_dump = payload(&capture_line(&omitted_env).await.unwrap());
        omitted_server.await.unwrap();
        assert_eq!(
            full_dump["assignments"]["decepticon"],
            json!(["anthropic/claude-opus-4-8", "openai/gpt-5.5"])
        );
        assert_eq!(
            omitted_dump["assignments"]["decepticon"],
            json!(["anthropic/claude-opus-4-8"])
        );
        assert_ne!(full_dump["assignments"], omitted_dump["assignments"]);
        assert!(!full_dump.to_string().contains("private-test-key"));
        assert!(!omitted_dump.to_string().contains("private-test-key"));
    }

    #[tokio::test]
    async fn missing_route_fails_closed() {
        let env = environment(&[("DECEPTICON_AUTH_PRIORITY", "openai_api".into())]);
        let error = capture_line(&env).await.unwrap_err();
        assert!(error.contains("not configured"));
    }
}
