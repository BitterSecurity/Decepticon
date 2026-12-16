use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use openshell_sdk::{OpenShellClient, raw};
use sha2::{Digest, Sha256};

use super::admission::verify_live_runtime;
use super::provision::{ensure_bound_sandbox, get_sandbox};
use super::public_web_policy::{PublicWebPolicy, compile};
use super::roe::sandbox_binding_digest;

const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const ENGINE: &[&str] = &["/usr/local/bin/decepticon-sandbox-web"];
const DEFAULT_IMAGE: &str = "decepticon-public-web:local";

fn web_binding(
    workspace_path: &str,
    policy_hash: &str,
    image: &str,
) -> Result<(String, String), String> {
    let image_hash = format!("{:x}", Sha256::digest(image.as_bytes()));
    let binding = sandbox_binding_digest(workspace_path, policy_hash, &image_hash)?;
    Ok((format!("dcptw-{}", &binding[..13]), binding))
}

pub struct PublicWebSandbox {
    client: OpenShellClient,
    workspace: String,
    image: String,
    policy: PublicWebPolicy,
    create_lock: tokio::sync::Mutex<()>,
}

impl PublicWebSandbox {
    pub fn new(
        client: OpenShellClient,
        workspace: String,
        image: Option<String>,
    ) -> Result<Self, String> {
        if workspace.trim().is_empty() {
            return Err("OpenShell public-web workspace name is missing".into());
        }
        Ok(Self {
            client,
            workspace,
            image: image
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_IMAGE.into()),
            policy: compile(),
            create_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub async fn execute(
        &self,
        workspace_path: &str,
        args: &[String],
        timeout_seconds: u64,
    ) -> Result<String, String> {
        if !matches!(args.first().map(String::as_str), Some("search" | "fetch")) {
            return Err("Unsupported public-web operation".into());
        }
        if !(1..=90).contains(&timeout_seconds) {
            return Err("Invalid public-web timeout".into());
        }
        let hash = &self.policy.canonical_hash;
        let (name, binding) = web_binding(workspace_path, hash, &self.image)?;
        let before = {
            let _held = self.create_lock.lock().await;
            ensure_bound_sandbox(
                &self.client,
                &name,
                &self.workspace,
                &binding,
                None,
                Some(&self.image),
                &self.policy.proto,
            )
            .await?
        };
        self.verify_image(&name).await?;
        let output = self
            .exec_fixed_command(&name, args, timeout_seconds)
            .await?;
        let after = verify_live_runtime(
            &self.client,
            &name,
            &self.workspace,
            &binding,
            &self.policy.proto,
        )
        .await?;
        self.verify_image(&name).await?;
        if after.sandbox_id != before.sandbox_id
            || after.runtime_generation != before.runtime_generation
            || after.policy_hash != before.policy_hash
        {
            return Err("OpenShell public-web sandbox changed during execution".into());
        }
        Ok(output)
    }

    async fn verify_image(&self, name: &str) -> Result<(), String> {
        let sandbox = get_sandbox(&self.client, name, &self.workspace)
            .await?
            .ok_or("OpenShell public-web sandbox is missing")?;
        let actual = sandbox
            .spec
            .as_ref()
            .and_then(|spec| spec.template.as_ref())
            .map(|template| template.image.as_str());
        if actual != Some(self.image.as_str()) {
            return Err("OpenShell public-web sandbox image does not match the binding".into());
        }
        Ok(())
    }

    async fn exec_fixed_command(
        &self,
        name: &str,
        args: &[String],
        timeout_seconds: u64,
    ) -> Result<String, String> {
        let mut grpc = self
            .client
            .raw_grpc_fresh()
            .await
            .map_err(|_| "OpenShell public-web authentication unavailable".to_string())?;
        let request = fixed_exec_request(name, &self.workspace, args, timeout_seconds);
        let collect = async {
            let mut events = grpc
                .exec_sandbox(request)
                .await
                .map_err(|error| format!("OpenShell public-web execution failed: {error}"))?
                .into_inner();
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut exited = false;
            while let Some(event) = events.next().await {
                let event = event
                    .map_err(|error| format!("OpenShell public-web stream failed: {error}"))?;
                match event.payload {
                    Some(raw::proto::exec_sandbox_event::Payload::Stdout(chunk)) => {
                        append_bounded(&mut stdout, &chunk.data, stderr.len())?;
                    }
                    Some(raw::proto::exec_sandbox_event::Payload::Stderr(chunk)) => {
                        append_bounded(&mut stderr, &chunk.data, stdout.len())?;
                    }
                    Some(raw::proto::exec_sandbox_event::Payload::Exit(_)) => exited = true,
                    _ => {}
                }
            }
            if !exited {
                return Err("OpenShell public-web execution ended without an exit event".into());
            }
            stdout.extend(stderr);
            String::from_utf8(stdout).map_err(|_| "OpenShell public-web output is not UTF-8".into())
        };
        tokio::time::timeout(Duration::from_secs(timeout_seconds + 10), collect)
            .await
            .map_err(|_| "OpenShell public-web execution timed out".to_string())?
    }
}

fn fixed_exec_request(
    name: &str,
    workspace: &str,
    args: &[String],
    timeout_seconds: u64,
) -> raw::ExecSandboxRequest {
    raw::ExecSandboxRequest {
        sandbox: name.into(),
        workspace_scope: Some(raw::proto::workspace_selector(workspace)),
        command: ENGINE
            .iter()
            .map(|part| (*part).into())
            .chain(args.iter().cloned())
            .collect(),
        environment: HashMap::from([
            ("DECEPTICON_MANAGED_SESSION".into(), "1".into()),
            ("DECEPTICON_OPEN_WEB_SESSION".into(), "1".into()),
            ("DECEPTICON_WORKSPACE_PATH".into(), String::new()),
            ("INSANE_LEARN".into(), "0".into()),
        ]),
        execution_timeout: Some(prost_types::Duration {
            seconds: timeout_seconds as i64,
            nanos: 0,
        }),
        no_login_shell: true,
        ..Default::default()
    }
}

fn append_bounded(output: &mut Vec<u8>, chunk: &[u8], other_len: usize) -> Result<(), String> {
    if chunk.len() > MAX_OUTPUT_BYTES.saturating_sub(output.len() + other_len) {
        return Err("OpenShell public-web output too large".into());
    }
    output.extend_from_slice(chunk);
    Ok(())
}

pub type PublicWebSandboxRef = Arc<PublicWebSandbox>;

#[cfg(test)]
mod tests {
    use super::*;
    use openshell_sdk::ClientConfig;

    #[test]
    fn web_image_change_creates_a_distinct_sandbox_binding() {
        let local = tempfile::tempdir().expect("workspace");
        let path = local.path().to_str().expect("workspace path");
        let policy_hash = compile().canonical_hash;
        let old = web_binding(path, &policy_hash, "engagement-image:old").expect("old binding");
        let new = web_binding(path, &policy_hash, DEFAULT_IMAGE).expect("new binding");
        assert!(new.0.starts_with("dcptw-"));
        assert_eq!(new.0.len(), 19);
        assert_ne!(old.0, new.0);
        assert_ne!(old.1, new.1);
        assert_ne!(
            new.0,
            super::super::roe::sandbox_name(path, &policy_hash, &policy_hash).unwrap()
        );
        assert_eq!(new, web_binding(path, &policy_hash, DEFAULT_IMAGE).unwrap());
    }

    #[test]
    fn output_bound_counts_stdout_and_stderr_together() {
        let mut stdout = vec![b'x'; MAX_OUTPUT_BYTES - 2];
        append_bounded(&mut stdout, b"y", 1).unwrap();
        assert!(append_bounded(&mut stdout, b"z", 1).is_err());
    }

    #[test]
    fn request_uses_fixed_rust_binary_and_no_engagement_files() {
        let url = "https://example.com/?x=$(touch /tmp/unwanted)".to_owned();
        let request = fixed_exec_request("web-1", "default", &["fetch".into(), url.clone()], 90);
        assert_eq!(
            request.command,
            vec!["/usr/local/bin/decepticon-sandbox-web", "fetch", &url]
        );
        assert_eq!(request.environment["DECEPTICON_OPEN_WEB_SESSION"], "1");
        assert_eq!(request.environment["DECEPTICON_WORKSPACE_PATH"], "");
        assert_eq!(request.environment["INSANE_LEARN"], "0");
        assert!(request.no_login_shell);
        assert_eq!(request.execution_timeout.unwrap().seconds, 90);
    }

    #[tokio::test]
    #[ignore = "requires a live OpenShell gateway and a sandbox image with the Rust web binary"]
    async fn live_search_uses_public_policy_without_engagement_roe() {
        let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
            .expect("DECEPTICON_OPENSHELL_ENDPOINT for live test");
        let gateway = if endpoint.contains("://") {
            endpoint
        } else {
            format!("http://{endpoint}")
        };
        let client = OpenShellClient::connect(ClientConfig::new(gateway))
            .await
            .expect("gateway connection");
        let workspace =
            std::env::var("DECEPTICON_OPENSHELL_WORKSPACE").unwrap_or_else(|_| "default".into());
        let image = std::env::var("DECEPTICON_PUBLIC_WEB_IMAGE").ok();
        let sandbox = PublicWebSandbox::new(client, workspace, image).expect("web sandbox");
        let local = tempfile::tempdir().expect("local workspace");
        let fetched = sandbox
            .execute(
                local.path().to_str().expect("workspace path"),
                &["fetch".into(), "https://example.com/".into()],
                60,
            )
            .await
            .expect("public web fetch");
        let fetched: serde_json::Value =
            serde_json::from_str(fetched.trim()).expect("web fetch JSON envelope");
        assert_eq!(fetched["ok"], true, "{fetched}");
        assert!(
            fetched["content"]
                .as_str()
                .is_some_and(|content| content.contains("Example Domain")),
            "{fetched}"
        );
        let output = sandbox
            .execute(
                local.path().to_str().expect("workspace path"),
                &[
                    "search".into(),
                    "example.com".into(),
                    "--provider".into(),
                    "duckduckgo".into(),
                ],
                60,
            )
            .await
            .expect("public web search");
        let envelope = serde_json::from_str::<serde_json::Value>(output.trim())
            .expect("web search JSON envelope");
        assert_eq!(envelope["provider"], "duckduckgo");
        assert!(
            envelope.get("error").is_none_or(serde_json::Value::is_null),
            "{envelope}"
        );
        assert!(
            envelope
                .get("hits")
                .and_then(serde_json::Value::as_array)
                .is_some()
        );
        let blocked = sandbox
            .execute(
                local.path().to_str().expect("workspace path"),
                &["fetch".into(), "http://127.0.0.1/".into()],
                30,
            )
            .await
            .expect("private address refusal envelope");
        let blocked: serde_json::Value =
            serde_json::from_str(blocked.trim()).expect("private address JSON envelope");
        assert_eq!(blocked["ok"], false, "{blocked}");
        assert!(
            blocked["trace"]
                .as_array()
                .is_some_and(|trace| trace.iter().any(|attempt| {
                    attempt["error"]
                        .as_str()
                        .is_some_and(|error| error.starts_with("ssrf_blocked:"))
                })),
            "{blocked}"
        );
    }
}
