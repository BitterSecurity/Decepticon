//! OSV package-version lookup for vulnerability research specialists.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::{Client, Url};
use serde_json::{Value, json};

#[path = "dependency_enrich.rs"]
mod dependency_enrich;

static DEFAULT_SERVICE: LazyLock<Arc<PackageService>> = LazyLock::new(|| {
    Arc::new(PackageService::new(
        Url::parse("https://api.osv.dev/v1/query").expect("OSV endpoint URL"),
    ))
});

pub(crate) struct PackageService {
    client: Client,
    endpoint: Url,
}

impl PackageService {
    pub(crate) fn new(endpoint: Url) -> Self {
        Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(8))
                .build()
                .expect("valid OSV HTTP client"),
            endpoint,
        }
    }

    pub(crate) async fn lookup(
        &self,
        package: &str,
        version: &str,
        ecosystem: &str,
    ) -> Vec<String> {
        let response = self
            .client
            .post(self.endpoint.clone())
            .json(&json!({
                "version": version,
                "package": {"name": package, "ecosystem": ecosystem},
            }))
            .send()
            .await;
        let Ok(response) = response.and_then(reqwest::Response::error_for_status) else {
            return Vec::new();
        };
        let Ok(data) = response.json::<Value>().await else {
            return Vec::new();
        };
        ids(&data)
    }
}

fn ids(data: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    for vuln in data["vulns"].as_array().into_iter().flatten() {
        if let Some(id) = vuln["id"].as_str().filter(|id| !id.is_empty()) {
            ids.push(id.to_owned());
        }
        for alias in vuln["aliases"].as_array().into_iter().flatten() {
            if let Some(alias) = alias.as_str()
                && alias.starts_with("CVE-")
                && !ids.iter().any(|id| id == alias)
            {
                ids.push(alias.to_owned());
            }
        }
    }
    ids
}

fn tool_with_service(service: Arc<PackageService>) -> ToolRef {
    tool_fn(
        "cve_by_package",
        "Query OSV for CVE and GHSA IDs affecting an installed package version.",
        json!({
            "type": "object",
            "properties": {
                "package": {"type": "string"},
                "version": {"type": "string"},
                "ecosystem": {"type": "string", "default": "PyPI"}
            },
            "required": ["package", "version"]
        }),
        move |args, _runtime| {
            let service = Arc::clone(&service);
            async move {
                let package = args.get("package").and_then(Value::as_str).unwrap_or("");
                let version = args.get("version").and_then(Value::as_str).unwrap_or("");
                let ecosystem = args
                    .get("ecosystem")
                    .and_then(Value::as_str)
                    .unwrap_or("PyPI");
                let ids = service.lookup(package, version, ecosystem).await;
                let output = json!({
                    "package": package,
                    "version": version,
                    "ecosystem": ecosystem,
                    "ids": ids,
                });
                Ok::<_, Fail>(Value::String(output.to_string()))
            }
        },
    )
    .into_ref()
}

pub fn tool() -> ToolRef {
    tool_with_service(Arc::clone(&DEFAULT_SERVICE))
}

pub(crate) async fn lookup_package(package: &str, version: &str, ecosystem: &str) -> Vec<String> {
    DEFAULT_SERVICE.lookup(package, version, ecosystem).await
}

#[cfg(test)]
pub(crate) fn package_service_at(endpoint: Url) -> PackageService {
    PackageService::new(endpoint)
}

/// Unattached enrichment ToolRef. Live roles keep calling `tool()`.
pub fn enrich_tool() -> ToolRef {
    dependency_enrich::tool()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::{AgentBuild, build_agent};

    #[test]
    fn preserves_python_id_and_cve_alias_order() {
        let data = json!({"vulns":[
            {"id":"GHSA-one","aliases":["CVE-2024-1111","OTHER-1"]},
            {"id":"GHSA-two","aliases":["CVE-2024-1111","CVE-2024-2222"]}
        ]});
        assert_eq!(
            ids(&data),
            ["GHSA-one", "CVE-2024-1111", "GHSA-two", "CVE-2024-2222"]
        );
        assert!(ids(&json!({})).is_empty());
    }

    #[tokio::test]
    async fn sends_osv_package_query_through_tool_and_degrades_on_http_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            for status in ["200 OK", "200 OK", "503 Service Unavailable"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                let request = String::from_utf8_lossy(&buffer[..count]);
                assert!(request.starts_with("POST /v1/query HTTP/1.1"));
                assert!(request.contains("\"version\":\"1.2.3\""));
                assert!(request.contains("\"name\":\"example\""));
                assert!(request.contains("\"ecosystem\":\"PyPI\""));
                seen.fetch_add(1, Ordering::SeqCst);
                let body =
                    json!({"vulns":[{"id":"GHSA-one","aliases":["CVE-2024-1111"]}]}).to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let service =
            PackageService::new(Url::parse(&format!("http://{address}/v1/query")).unwrap());
        assert_eq!(
            service.lookup("example", "1.2.3", "PyPI").await,
            ["GHSA-one", "CVE-2024-1111"]
        );
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "cve_by_package",
                        json!({"package":"example","version":"1.2.3"}),
                        "package-1",
                    )],
                ),
                json!("Record checked."),
            ])),
            role: "detector".into(),
            system_prompt: "Read package vulnerabilities as reference data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool_with_service(Arc::new(service))],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Check package"}]}))
            .await
            .unwrap()
            .value;
        let tool_reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("package-1")
            })
            .unwrap();
        let output = messages::content_text(tool_reply);
        let body = output
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness quarantines external OSV data");
        let envelope: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            envelope,
            json!({
                "package":"example",
                "version":"1.2.3",
                "ecosystem":"PyPI",
                "ids":["GHSA-one","CVE-2024-1111"]
            })
        );
        let service =
            PackageService::new(Url::parse(&format!("http://{address}/v1/query")).unwrap());
        assert!(service.lookup("example", "1.2.3", "PyPI").await.is_empty());
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    #[ignore = "requires the live OSV API"]
    async fn live_osv_query_returns_known_package_advisory() {
        let ids = DEFAULT_SERVICE.lookup("lodash", "4.17.20", "npm").await;
        assert!(ids.iter().any(|id| id == "GHSA-29mw-wpgm-hmr9"));
    }
}
