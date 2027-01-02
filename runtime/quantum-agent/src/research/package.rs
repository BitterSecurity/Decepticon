//! OSV package-version lookup for vulnerability research specialists.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::{Value, json};

#[path = "dependency_enrich.rs"]
mod dependency_enrich;

static DEFAULT_SERVICE: LazyLock<Arc<PackageService>> = LazyLock::new(|| {
    Arc::new(PackageService::new(
        Url::parse("https://api.osv.dev/v1/query").expect("OSV endpoint URL"),
    ))
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LookupStatus {
    Ok,
    /// OSV had more pages than were read.
    Incomplete,
    /// OSV gave no usable answer.
    Unavailable,
}

/// OSV's answer for one package version. Empty `ids` mean "no known advisory"
/// only when `status` is `Ok`.
#[derive(Clone, Debug)]
pub(crate) struct PackageAdvisories {
    pub status: LookupStatus,
    pub ids: Vec<String>,
    pub error: Option<String>,
}

impl PackageAdvisories {
    fn from_response(data: &Value) -> Self {
        let partial = data["next_page_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty());
        Self {
            status: if partial {
                LookupStatus::Incomplete
            } else {
                LookupStatus::Ok
            },
            ids: ids(data),
            error: partial.then(|| "OSV has more results than were read".into()),
        }
    }

    pub(crate) fn unavailable(error: String) -> Self {
        Self {
            status: LookupStatus::Unavailable,
            ids: Vec::new(),
            error: Some(error),
        }
    }

    /// IDs of malware advisories. Every other ID is an ordinary vulnerability.
    pub(crate) fn malicious_ids(&self) -> Vec<&str> {
        self.ids
            .iter()
            .map(String::as_str)
            .filter(|id| id.starts_with("MAL-"))
            .collect()
    }
}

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
    ) -> PackageAdvisories {
        match self.query(package, version, ecosystem).await {
            Ok(data) => PackageAdvisories::from_response(&data),
            Err(error) => PackageAdvisories::unavailable(error),
        }
    }

    async fn query(&self, package: &str, version: &str, ecosystem: &str) -> Result<Value, String> {
        let response = self
            .client
            .post(self.endpoint.clone())
            .json(&json!({
                "version": version,
                "package": {"name": package, "ecosystem": ecosystem},
            }))
            .send()
            .await
            .map_err(|error| format!("OSV request failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("OSV replied {}", status.as_u16()));
        }
        match response.json::<Value>().await {
            Ok(data) if data.is_object() => Ok(data),
            _ => Err("OSV sent an unreadable response".into()),
        }
    }
}

fn ids(data: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    for vuln in data["vulns"].as_array().into_iter().flatten() {
        if let Some(id) = vuln["id"].as_str().filter(|id| !id.is_empty())
            && !ids.iter().any(|seen| seen == id)
        {
            ids.push(id.to_owned());
        }
        for alias in vuln["aliases"].as_array().into_iter().flatten() {
            if let Some(alias) = alias.as_str()
                && (alias.starts_with("CVE-") || alias.starts_with("MAL-"))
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
        "Query OSV for vulnerability and malware advisories affecting an installed package version. Empty ids mean no known advisory only when status is ok; incomplete and unavailable mean the package was not fully checked. malicious_ids name known malware, not an ordinary CVE.",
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
                let advisories = service.lookup(package, version, ecosystem).await;
                let mut output = json!({
                    "package": package,
                    "version": version,
                    "ecosystem": ecosystem,
                    "status": advisories.status,
                    "ids": advisories.ids,
                    "malicious_ids": advisories.malicious_ids(),
                });
                if let Some(error) = advisories.error {
                    output["error"] = json!(error);
                }
                Ok::<_, Fail>(Value::String(output.to_string()))
            }
        },
    )
    .into_ref()
}

pub fn tool() -> ToolRef {
    tool_with_service(Arc::clone(&DEFAULT_SERVICE))
}

pub(crate) async fn lookup_package(
    package: &str,
    version: &str,
    ecosystem: &str,
) -> PackageAdvisories {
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

    #[test]
    fn separates_malware_from_vulnerabilities_without_repeats() {
        let advisories = PackageAdvisories::from_response(&json!({"vulns":[
            {"id":"GHSA-one","aliases":["MAL-2025-1","CVE-2024-1111"]},
            {"id":"MAL-2025-1"},
            {"id":"MAL-2025-2"}
        ]}));
        assert_eq!(advisories.status, LookupStatus::Ok);
        assert_eq!(
            advisories.ids,
            ["GHSA-one", "MAL-2025-1", "CVE-2024-1111", "MAL-2025-2"]
        );
        assert_eq!(advisories.malicious_ids(), ["MAL-2025-1", "MAL-2025-2"]);
    }

    /// Serves one response, then returns what the tool reports for it.
    async fn tool_output(status: &str, body: &str) -> Value {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await.unwrap();
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        tool_output_from(format!("http://{address}/v1/query")).await
    }

    async fn tool_output_from(endpoint: String) -> Value {
        let service = PackageService::new(Url::parse(&endpoint).unwrap());
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "cve_by_package",
                        json!({"package":"example","version":"1.2.3","ecosystem":"npm"}),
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
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("package-1")
            })
            .unwrap();
        let output = messages::content_text(reply);
        let body = output
            .strip_prefix("<untrusted_tool_output>\n")
            .and_then(|value| value.strip_suffix("\n</untrusted_tool_output>"))
            .expect("Harness quarantines external OSV data");
        serde_json::from_str(body).unwrap()
    }

    #[tokio::test]
    async fn tool_tells_a_clean_package_from_a_failed_or_partial_lookup() {
        let clean = tool_output("200 OK", "{}").await;
        assert_eq!(
            clean,
            json!({
                "package":"example","version":"1.2.3","ecosystem":"npm",
                "status":"ok","ids":[],"malicious_ids":[]
            })
        );

        let partial = tool_output(
            "200 OK",
            r#"{"vulns":[{"id":"MAL-2025-1"}],"next_page_token":"more"}"#,
        )
        .await;
        assert_eq!(partial["status"], "incomplete");
        assert_eq!(partial["malicious_ids"], json!(["MAL-2025-1"]));
        assert!(partial["error"].is_string());

        for (status, body, error) in [
            ("503 Service Unavailable", "{}", "OSV replied 503"),
            ("400 Bad Request", "{}", "OSV replied 400"),
            ("200 OK", "not json", "OSV sent an unreadable response"),
            ("200 OK", "[]", "OSV sent an unreadable response"),
        ] {
            let failed = tool_output(status, body).await;
            assert_eq!(failed["status"], "unavailable", "{status} {body}");
            assert_eq!(failed["ids"], json!([]));
            assert_eq!(failed["error"], error);
        }

        let unreachable = tool_output_from("http://127.0.0.1:1/v1/query".into()).await;
        assert_eq!(unreachable["status"], "unavailable");
        assert!(
            unreachable["error"]
                .as_str()
                .unwrap()
                .starts_with("OSV request failed")
        );
    }

    #[tokio::test]
    async fn sends_osv_package_query() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            let count = stream.read(&mut buffer).await.unwrap();
            let body = json!({"vulns":[{"id":"GHSA-one","aliases":["CVE-2024-1111"]}]}).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buffer[..count]).into_owned()
        });
        let service =
            PackageService::new(Url::parse(&format!("http://{address}/v1/query")).unwrap());
        let advisories = service.lookup("example", "1.2.3", "PyPI").await;
        assert_eq!(advisories.status, LookupStatus::Ok);
        assert_eq!(advisories.ids, ["GHSA-one", "CVE-2024-1111"]);
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /v1/query HTTP/1.1"));
        assert!(request.contains("\"version\":\"1.2.3\""));
        assert!(request.contains("\"name\":\"example\""));
        assert!(request.contains("\"ecosystem\":\"PyPI\""));
    }

    #[tokio::test]
    #[ignore = "requires the live OSV API"]
    async fn live_osv_query_returns_known_package_advisory() {
        let lodash = DEFAULT_SERVICE.lookup("lodash", "4.17.20", "npm").await;
        assert!(lodash.ids.iter().any(|id| id == "GHSA-29mw-wpgm-hmr9"));
        assert!(lodash.malicious_ids().is_empty());
        let malware = DEFAULT_SERVICE
            .lookup("flatmap-stream", "0.1.1", "npm")
            .await;
        assert_eq!(malware.malicious_ids(), ["MAL-2025-20690"]);
    }
}
