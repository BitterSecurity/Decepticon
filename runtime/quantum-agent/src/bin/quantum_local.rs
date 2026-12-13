//! Read-only CLI for the local Rust Quantum operator contract.

use std::{net::IpAddr, process::ExitCode, time::Duration};

use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use url::Host;

const MAX_RESPONSE_BYTES: usize = 65_536;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Protocol,
    Bundles,
}

#[derive(Debug)]
struct Args {
    api_url: Url,
    command: Command,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Capability {
    RolePurpose,
    RoeValidate,
    BundleInventory,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProtocolV1 {
    schema_version: u32,
    runtime: String,
    capabilities: Vec<Capability>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Bundle {
    name: String,
    enabled: bool,
    graphs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Inventory {
    bundles: Vec<Bundle>,
    toggle_supported: bool,
}

fn usage() -> &'static str {
    "Usage: quantum_local --api-url http://127.0.0.1:PORT <protocol|bundles>\n\
     Read the local Rust Quantum operator metadata. The URL must use a loopback IP literal."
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
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--api-url" if api_url.is_none() => {
                api_url = Some(parse_url(&args.next().ok_or("--api-url requires a URL")?)?);
            }
            "protocol" if command.is_none() => command = Some(Command::Protocol),
            "bundles" if command.is_none() => command = Some(Command::Bundles),
            _ => return Err(format!("unknown or duplicate argument: {arg}")),
        }
    }
    Ok(Some(Args {
        api_url: api_url.ok_or("--api-url is required")?,
        command: command.ok_or("protocol or bundles is required")?,
    }))
}

async fn get_bounded(client: &Client, base: &Url, path: &str) -> Result<Vec<u8>, String> {
    let url = base.join(path).map_err(|_| "invalid local route")?;
    let mut response = client
        .get(url)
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

async fn run(args: Args) -> Result<String, String> {
    let client = Client::builder()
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
                .any(|item| matches!(item, Capability::BundleInventory))
            {
                return Err("local Quantum does not advertise bundle inventory".into());
            }
            let body = get_bounded(&client, &args.api_url, "/_decepticon/bundles").await?;
            let inventory: Inventory = serde_json::from_slice(&body)
                .map_err(|_| "invalid local Quantum bundle inventory")?;
            serde_json::to_string_pretty(&inventory)
                .map_err(|_| "cannot encode local Quantum bundle inventory".into())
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
    use axum::{Json, Router, routing::get};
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
}
