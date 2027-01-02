use std::{net::IpAddr, process::ExitCode, time::Duration};

use reqwest::{Client, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Host;

const MAX_RESPONSE_BYTES: usize = 65_536;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug)]
enum Command {
    Protocol,
    Bundles,
    Sessions {
        engagement: String,
        workspace_path: String,
        limit: u8,
        offset: u32,
    },
    Session {
        engagement: String,
        workspace_path: String,
        thread_id: String,
    },
}

#[derive(Clone, Copy, Debug)]
enum RequestedCommand {
    Protocol,
    Bundles,
    Sessions,
    Session,
}

#[derive(Debug)]
struct Args {
    api_url: Url,
    command: Command,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProtocolV1 {
    schema_version: u32,
    runtime: String,
    capabilities: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Bundle {
    name: String,
    enabled: bool,
    graphs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct PluginResolution {
    source: String,
    value: Option<String>,
    enabled: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Inventory {
    bundles: Vec<Bundle>,
    toggle_supported: bool,
    resolution: PluginResolution,
}

#[derive(Debug, Deserialize)]
struct ThreadRecord {
    thread_id: String,
    updated_at: String,
    metadata: Option<ThreadMetadata>,
    status: Option<ThreadStatus>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ThreadStatus {
    Idle,
    Busy,
    Interrupted,
    Error,
}

#[derive(Debug, Deserialize)]
struct ThreadMetadata {
    engagement_name: Option<String>,
    workspace_path: Option<String>,
    #[serde(rename = "assistantId")]
    assistant_id: Option<String>,
    decepticon_assistant: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummary {
    thread_id: String,
    assistant_id: String,
    updated_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionPage {
    schema_version: u8,
    status: &'static str,
    engagement: String,
    sessions: Vec<SessionSummary>,
    next_offset: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionStatus {
    schema_version: u8,
    status: &'static str,
    engagement: String,
    thread_id: String,
    assistant_id: String,
    thread_status: ThreadStatus,
    updated_at: String,
}

fn usage() -> &'static str {
    "Usage: quantum_local --api-url http://127.0.0.1:PORT <protocol|bundles|sessions|session>\n\
     sessions requires --engagement SLUG --workspace-path PATH [--limit 1..20] [--offset 0..10000].\n\
     session requires --engagement SLUG --workspace-path PATH --thread-id UUID.\n\
     Read local Rust Quantum metadata. The URL must use a loopback IP literal."
}

fn engagement_slug(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw.len() > 100
        || !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("--engagement requires a slug of 1 to 100 letters, digits, '-' or '_'".into());
    }
    Ok(raw.to_owned())
}

fn workspace_binding(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 4096 || raw.trim() != raw || raw.chars().any(char::is_control)
    {
        return Err("--workspace-path requires a non-empty path without control characters".into());
    }
    Ok(raw.to_owned())
}

fn parse_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "invalid --api-url".to_owned())?;
    // Url normalizes the explicit default port (:80) to None.
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let explicit_port = if authority.starts_with('[') {
        authority
            .split_once(']')
            .is_some_and(|(_, suffix)| suffix.starts_with(':'))
    } else {
        authority.rsplit_once(':').is_some()
    };
    let host = match url.host() {
        Some(Host::Ipv4(address)) => IpAddr::V4(address),
        Some(Host::Ipv6(address)) => IpAddr::V6(address),
        _ => return Err("--api-url requires a loopback IP literal".to_owned()),
    };
    if url.scheme() != "http"
        || !host.is_loopback()
        || !explicit_port
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("--api-url requires a plain HTTP loopback origin with an explicit port".into());
    }
    Ok(url)
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Args>, String> {
    let mut args = args.into_iter();
    let mut api_url = None;
    let mut command = None;
    let mut engagement = None;
    let mut workspace_path = None;
    let mut limit = None;
    let mut offset = None;
    let mut thread_id = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--api-url" if api_url.is_none() => {
                api_url = Some(parse_url(&args.next().ok_or("--api-url requires a URL")?)?);
            }
            "--engagement" if engagement.is_none() => {
                engagement = Some(engagement_slug(
                    &args.next().ok_or("--engagement requires a slug")?,
                )?);
            }
            "--workspace-path" if workspace_path.is_none() => {
                workspace_path = Some(workspace_binding(
                    &args.next().ok_or("--workspace-path requires a path")?,
                )?);
            }
            "--limit" if limit.is_none() => {
                let value = args.next().ok_or("--limit requires a number")?;
                let value = value.parse::<u8>().map_err(|_| "--limit must be 1 to 20")?;
                if !(1..=20).contains(&value) {
                    return Err("--limit must be 1 to 20".into());
                }
                limit = Some(value);
            }
            "--offset" if offset.is_none() => {
                let value = args.next().ok_or("--offset requires a number")?;
                let value = value
                    .parse::<u32>()
                    .map_err(|_| "--offset must be 0 to 10000")?;
                if value > 10_000 {
                    return Err("--offset must be 0 to 10000".into());
                }
                offset = Some(value);
            }
            "--thread-id" if thread_id.is_none() => {
                let value = args.next().ok_or("--thread-id requires a UUID")?;
                let parsed =
                    uuid::Uuid::parse_str(&value).map_err(|_| "--thread-id requires a UUID")?;
                if parsed.to_string() != value {
                    return Err("--thread-id requires a canonical UUID".into());
                }
                thread_id = Some(value);
            }
            "protocol" if command.is_none() => command = Some(RequestedCommand::Protocol),
            "bundles" if command.is_none() => command = Some(RequestedCommand::Bundles),
            "sessions" if command.is_none() => command = Some(RequestedCommand::Sessions),
            "session" if command.is_none() => command = Some(RequestedCommand::Session),
            _ => return Err(format!("unknown or duplicate argument: {arg}")),
        }
    }
    let command = match command.ok_or("protocol, bundles, sessions or session is required")? {
        RequestedCommand::Sessions if thread_id.is_none() => Command::Sessions {
            engagement: engagement.ok_or("sessions requires --engagement")?,
            workspace_path: workspace_path.ok_or("sessions requires --workspace-path")?,
            limit: limit.unwrap_or(20),
            offset: offset.unwrap_or(0),
        },
        RequestedCommand::Session if limit.is_none() && offset.is_none() => Command::Session {
            engagement: engagement.ok_or("session requires --engagement")?,
            workspace_path: workspace_path.ok_or("session requires --workspace-path")?,
            thread_id: thread_id.ok_or("session requires --thread-id")?,
        },
        RequestedCommand::Protocol
            if engagement.is_none()
                && workspace_path.is_none()
                && limit.is_none()
                && offset.is_none()
                && thread_id.is_none() =>
        {
            Command::Protocol
        }
        RequestedCommand::Bundles
            if engagement.is_none()
                && workspace_path.is_none()
                && limit.is_none()
                && offset.is_none()
                && thread_id.is_none() =>
        {
            Command::Bundles
        }
        _ => return Err("session options require the matching session command".into()),
    };
    Ok(Some(Args {
        api_url: api_url.ok_or("--api-url is required")?,
        command,
    }))
}

async fn read_bounded(request: RequestBuilder) -> Result<Vec<u8>, String> {
    let mut response = request
        .send()
        .await
        .map_err(|_| "local Quantum request failed")?;
    if response.status() != StatusCode::OK {
        return Err(format!("local Quantum returned HTTP {}", response.status()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "local Quantum response failed")?
    {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err("local Quantum response exceeds 64 KiB".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn get_bounded(client: &Client, base: &Url, path: &str) -> Result<Vec<u8>, String> {
    let url = base.join(path).map_err(|_| "invalid local route")?;
    read_bounded(client.get(url)).await
}

fn scoped_session(
    record: &ThreadRecord,
    engagement: &str,
    workspace_path: &str,
) -> Result<String, String> {
    let metadata = record
        .metadata
        .as_ref()
        .ok_or("local Quantum session has no engagement metadata")?;
    if metadata.engagement_name.as_deref() != Some(engagement) {
        return Err("local Quantum returned a session outside the requested engagement".into());
    }
    if metadata.workspace_path.as_deref() != Some(workspace_path) {
        return Err("local Quantum returned a session outside the requested workspace".into());
    }
    let assistant_id = metadata
        .assistant_id
        .as_ref()
        .or(metadata.decepticon_assistant.as_ref())
        .ok_or("local Quantum session has no supported assistant")?;
    if !matches!(
        assistant_id.as_str(),
        "decepticon" | "soundwave" | "autohunt" | "autobot"
    ) {
        return Err("local Quantum session has no supported assistant".into());
    }
    if uuid::Uuid::parse_str(&record.thread_id).is_err()
        || chrono::DateTime::parse_from_rfc3339(&record.updated_at).is_err()
    {
        return Err("local Quantum session has invalid identity or timestamp".into());
    }
    Ok(assistant_id.clone())
}

fn session_page(
    body: &[u8],
    engagement: String,
    workspace_path: &str,
    limit: u8,
    offset: u32,
) -> Result<String, String> {
    let records: Vec<ThreadRecord> =
        serde_json::from_slice(body).map_err(|_| "invalid local Quantum session page")?;
    if records.len() > usize::from(limit) {
        return Err("local Quantum returned too many sessions".into());
    }
    let mut sessions = Vec::with_capacity(records.len());
    let mut seen = std::collections::HashSet::new();
    for record in records {
        let assistant_id = scoped_session(&record, &engagement, workspace_path)?;
        if !seen.insert(record.thread_id.clone()) {
            return Err("local Quantum session page has invalid identity or timestamp".into());
        }
        sessions.push(SessionSummary {
            thread_id: record.thread_id,
            assistant_id,
            updated_at: record.updated_at,
        });
    }
    let next_offset = (sessions.len() == usize::from(limit))
        .then_some(offset + u32::from(limit))
        .filter(|next| *next <= 10_000);
    serde_json::to_string_pretty(&SessionPage {
        schema_version: 1,
        status: "unverified_server_metadata",
        engagement,
        sessions,
        next_offset,
    })
    .map_err(|_| "cannot encode local Quantum session page".into())
}

fn session_status(
    body: &[u8],
    engagement: String,
    workspace_path: &str,
    requested_id: &str,
) -> Result<String, String> {
    let record: ThreadRecord =
        serde_json::from_slice(body).map_err(|_| "invalid local Quantum session")?;
    if record.thread_id != requested_id {
        return Err("local Quantum returned another session".into());
    }
    let assistant_id = scoped_session(&record, &engagement, workspace_path)?;
    let thread_status = record.status.ok_or("local Quantum session has no status")?;
    serde_json::to_string_pretty(&SessionStatus {
        schema_version: 1,
        status: "unverified_server_metadata",
        engagement,
        thread_id: record.thread_id,
        assistant_id,
        thread_status,
        updated_at: record.updated_at,
    })
    .map_err(|_| "cannot encode local Quantum session status".into())
}

async fn run(args: Args) -> Result<String, String> {
    let client = decepticon_quantum_runtime::api_auth::with_client_token(Client::builder())
        .timeout(REQUEST_TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "cannot create local HTTP client")?;
    let body = get_bounded(&client, &args.api_url, "/_decepticon/local/protocol").await?;
    let protocol: ProtocolV1 =
        serde_json::from_slice(&body).map_err(|_| "invalid local Quantum protocol response")?;
    if protocol.schema_version != 1 || protocol.runtime != "quantum-rust" {
        return Err("unsupported local Quantum protocol".into());
    }
    match args.command {
        Command::Protocol => serde_json::to_string_pretty(&protocol)
            .map_err(|_| "cannot encode local Quantum protocol".into()),
        Command::Bundles => {
            if !protocol
                .capabilities
                .iter()
                .any(|item| item == "bundle-inventory")
            {
                return Err("local Quantum does not advertise bundle inventory".into());
            }
            let body = get_bounded(&client, &args.api_url, "/_decepticon/bundles").await?;
            let inventory: Inventory = serde_json::from_slice(&body)
                .map_err(|_| "invalid local Quantum bundle inventory")?;
            serde_json::to_string_pretty(&inventory)
                .map_err(|_| "cannot encode local Quantum bundle inventory".into())
        }
        Command::Sessions {
            engagement,
            workspace_path,
            limit,
            offset,
        } => {
            let url = args
                .api_url
                .join("/threads/search")
                .map_err(|_| "invalid local route")?;
            let body = read_bounded(client.post(url).json(&json!({
                "metadata": {"engagement_name": engagement, "workspace_path": workspace_path},
                "sort_by": "updated_at",
                "sort_order": "desc",
                "limit": limit,
                "offset": offset,
            })))
            .await?;
            session_page(&body, engagement, &workspace_path, limit, offset)
        }
        Command::Session {
            engagement,
            workspace_path,
            thread_id,
        } => {
            let body =
                get_bounded(&client, &args.api_url, &format!("/threads/{thread_id}")).await?;
            session_status(&body, engagement, &workspace_path, &thread_id)
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use serde_json::{Value, json};

    async fn serve(router: Router) -> (Url, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = parse_url(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (url, task)
    }

    #[test]
    fn rejects_non_loopback_and_non_origin_urls() {
        for url in [
            "http://192.168.1.1:8000",
            "http://localhost:8000",
            "https://127.0.0.1:8000",
            "http://127.0.0.1:8000/other",
            "http://127.0.0.1:8000?token=secret",
            "http://user:password@127.0.0.1:8000",
        ] {
            assert!(parse_url(url).is_err(), "accepted {url}");
        }
        assert!(parse_url("http://127.0.0.1").is_err());
        assert!(parse_url("http://127.0.0.1:80").is_ok());
        assert!(parse_url("http://[::1]:80").is_ok());
    }

    #[tokio::test]
    async fn reads_real_quantum_protocol_and_bundles() {
        let (url, task) = serve(decepticon_quantum_runtime::operator_api::routes([])).await;
        let protocol = run(Args {
            api_url: url.clone(),
            command: Command::Protocol,
        })
        .await
        .unwrap();
        let protocol: Value = serde_json::from_str(&protocol).unwrap();
        assert_eq!(protocol["schemaVersion"], 1);
        assert_eq!(protocol["runtime"], "quantum-rust");
        assert!(
            protocol["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("bundle-inventory"))
        );
        let bundles = run(Args {
            api_url: url,
            command: Command::Bundles,
        })
        .await
        .unwrap();
        let bundles: Value = serde_json::from_str(&bundles).unwrap();
        assert_eq!(bundles["bundles"][0]["name"], "standard");
        assert_eq!(bundles["bundles"][0]["enabled"], false);
        assert_eq!(bundles["toggle_supported"], false);
        assert!(bundles["resolution"]["source"].as_str().is_some());
        assert!(bundles["resolution"]["enabled"].as_array().is_some());
        task.abort();
    }

    #[tokio::test]
    async fn rejects_unknown_schema_before_inventory_request() {
        let router = Router::new()
            .route(
                "/_decepticon/local/protocol",
                get(|| async {
                    Json(json!({"schemaVersion": 2, "runtime": "quantum-rust", "capabilities": ["bundle-inventory"]}))
                }),
            )
            .route("/_decepticon/bundles", get(|| async { panic!("inventory should not be requested") }));
        let (url, task) = serve(router).await;
        let error = run(Args {
            api_url: url,
            command: Command::Bundles,
        })
        .await
        .unwrap_err();
        assert_eq!(error, "unsupported local Quantum protocol");
        task.abort();
    }

    #[tokio::test]
    async fn refuses_unadvertised_bundle_inventory() {
        let router = Router::new().route(
            "/_decepticon/local/protocol",
            get(|| async {
                Json(json!({"schemaVersion": 1, "runtime": "quantum-rust", "capabilities": ["role-purpose"]}))
            }),
        );
        let (url, task) = serve(router).await;
        let error = run(Args {
            api_url: url,
            command: Command::Bundles,
        })
        .await
        .unwrap_err();
        assert_eq!(error, "local Quantum does not advertise bundle inventory");
        task.abort();
    }

    #[test]
    fn sessions_requires_one_bounded_explicit_page() {
        let valid = [
            "--api-url",
            "http://127.0.0.1:80",
            "sessions",
            "--engagement",
            "local-review",
            "--workspace-path",
            "/workspace",
            "--limit",
            "20",
            "--offset",
            "10000",
        ]
        .map(str::to_owned);
        assert!(parse(valid).is_ok());
        for extra in [
            vec!["sessions", "--engagement", "local-review", "--limit", "0"],
            vec!["sessions", "--engagement", "local-review", "--limit", "21"],
            vec![
                "sessions",
                "--engagement",
                "local-review",
                "--offset",
                "10001",
            ],
            vec!["sessions", "--engagement", "../foreign"],
            vec!["bundles", "--engagement", "local-review"],
        ] {
            assert!(
                parse(
                    std::iter::once("--api-url".to_owned())
                        .chain(std::iter::once("http://127.0.0.1:80".to_owned()))
                        .chain(["--workspace-path".to_owned(), "/workspace".to_owned()])
                        .chain(extra.into_iter().map(str::to_owned))
                )
                .is_err()
            );
        }
        assert!(
            parse(
                [
                    "--api-url",
                    "http://127.0.0.1:80",
                    "sessions",
                    "--engagement",
                    "local-review",
                ]
                .map(str::to_owned)
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn sessions_rejects_foreign_legacy_and_overfull_pages() {
        for rows in [
            json!([{"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"engagement_name":"foreign","workspace_path":"/workspace","assistantId":"decepticon"}}]),
            json!([{"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"assistantId":"decepticon"}}]),
            json!([
                {"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"engagement_name":"local-review","workspace_path":"/workspace","assistantId":"decepticon"}},
                {"thread_id":"2e4e8c1f-e9c0-4f5a-852f-ae4b2c2abb1f","updated_at":"2026-12-13T00:00:01Z","metadata":{"engagement_name":"local-review","workspace_path":"/workspace","assistantId":"decepticon"}}
            ]),
            json!([{"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"engagement_name":"local-review","workspace_path":"/workspace","assistantId":"blue_cell"}}]),
            json!([{"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"engagement_name":"local-review","assistantId":"decepticon"}}]),
            json!([{"thread_id":"c7d9c82f-8e31-447f-834e-f014bb13f0c0","updated_at":"2026-12-13T00:00:00Z","metadata":{"engagement_name":"local-review","workspace_path":"/foreign","assistantId":"decepticon"}}]),
        ] {
            let router = decepticon_quantum_runtime::operator_api::routes([]).route(
                "/threads/search",
                post(move || {
                    let rows = rows.clone();
                    async move { Json(rows) }
                }),
            );
            let (url, task) = serve(router).await;
            let result = run(Args {
                api_url: url,
                command: Command::Sessions {
                    engagement: "local-review".into(),
                    workspace_path: "/workspace".into(),
                    limit: 1,
                    offset: 0,
                },
            })
            .await;
            assert!(result.is_err());
            task.abort();
        }
    }

    #[test]
    fn session_requires_canonical_id_and_matching_options() {
        let prefix = [
            "--api-url",
            "http://127.0.0.1:80",
            "session",
            "--engagement",
            "audit",
            "--workspace-path",
            "/workspace",
        ];
        let id = "c7d9c82f-8e31-447f-834e-f014bb13f0c0";
        assert!(
            parse(
                prefix
                    .into_iter()
                    .chain(["--thread-id", id])
                    .map(str::to_owned)
            )
            .is_ok()
        );
        for suffix in [
            vec!["--thread-id", "not-a-uuid"],
            vec!["--thread-id", "C7D9C82F-8E31-447F-834E-F014BB13F0C0"],
            vec!["--thread-id", id, "--limit", "1"],
            vec!["--thread-id", id, "--offset", "0"],
        ] {
            assert!(parse(prefix.into_iter().chain(suffix).map(str::to_owned)).is_err());
        }
        assert!(parse(prefix.into_iter().map(str::to_owned)).is_err());
    }

    #[test]
    fn session_rejects_changed_identity_and_unknown_status() {
        let requested = "c7d9c82f-8e31-447f-834e-f014bb13f0c0";
        let base = json!({
            "thread_id": requested,
            "updated_at": "2026-12-13T00:00:00Z",
            "status": "idle",
            "metadata": {
                "engagement_name": "audit",
                "workspace_path": "/workspace",
                "assistantId": "decepticon"
            }
        });
        for (field, replacement) in [
            ("thread_id", json!("2e4e8c1f-e9c0-4f5a-852f-ae4b2c2abb1f")),
            ("status", json!("completed")),
            ("updated_at", json!("invalid")),
        ] {
            let mut response = base.clone();
            response[field] = replacement;
            assert!(
                session_status(
                    &serde_json::to_vec(&response).unwrap(),
                    "audit".into(),
                    "/workspace",
                    requested
                )
                .is_err()
            );
        }
    }
}
