//! Orchestrator-only workload control over the launcher's Unix socket.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quantum_agent_harness::agents::{
    Fut, HookOut, Middleware, ModelCall, ModelResult, Next, content_blocks, system_message,
};
use quantum_agent_harness::prelude::{Fail, NodeCtx, ToolRef, messages, tool_fn};
use serde_json::{Map, Value, json};

const DEFAULT_SOCKET: &str = "/var/run/decepticon-ops.sock";
const OPS_POLL_TIMEOUT: Duration = Duration::from_secs(5);
const POLICY: &str = "<OPSCONTROL_POLICY>\n- ops_start returns immediately with state starting. A later system-reminder reports running, stopped, or unknown; do not poll ops_status waiting for it.\n- A stopped or unknown reminder blocks the dependent specialist objective.\n- ops_status is for reachability checks, lost notifications, or an operator status request.\n</OPSCONTROL_POLICY>";

#[derive(Clone)]
pub struct OpsClient {
    http: reqwest::Client,
}

impl OpsClient {
    pub fn from_env() -> Result<Option<Self>, String> {
        let configured = std::env::var_os("DECEPTICON_OPSCONTROL_SOCK");
        let path = configured
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET));
        Self::attach(path, configured.is_some())
    }

    fn attach(socket: PathBuf, required: bool) -> Result<Option<Self>, String> {
        if socket.as_os_str().is_empty() {
            return Err("OpsControl socket path is empty".into());
        }
        match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(_) => Self::new(socket).map(Some),
            Err(error)
                if !required
                    && error.kind() == ErrorKind::NotFound
                    && matches!(
                        std::fs::symlink_metadata(&socket),
                        Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound
                    ) =>
            {
                Ok(None)
            }
            Err(error) => Err(format!(
                "cannot connect to OpsControl socket {}: {error}",
                socket.display()
            )),
        }
    }

    pub fn new(socket: PathBuf) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .unix_socket(socket)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { http })
    }

    async fn request(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        engagement: Option<&str>,
    ) -> Result<Value, String> {
        let mut url = url::Url::parse("http://opscontrol").expect("fixed opscontrol URL");
        url.path_segments_mut()
            .expect("fixed URL supports paths")
            .extend(segments.iter().copied());
        let mut request = self.http.request(method, url);
        if let Some(engagement) = engagement {
            request = request.query(&[("engagement", engagement)]);
        }
        let response = request
            .send()
            .await
            .map_err(|error| format!("opscontrol_unreachable: {error}"))?;
        let status = response.status();
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        let value = serde_json::from_slice(&body)
            .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&body)}));
        if !status.is_success() {
            return Err(format!(
                "opscontrol_http_error {}: {value}",
                status.as_u16()
            ));
        }
        Ok(value)
    }

    pub async fn profiles(&self) -> Result<Vec<Value>, String> {
        Ok(self
            .request(reqwest::Method::GET, &["v1", "profiles"], None)
            .await?
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    async fn health(&self) -> Result<Value, String> {
        self.request(reqwest::Method::GET, &["v1", "health"], None)
            .await
    }

    async fn start(&self, workload: &str, engagement: Option<&str>) -> Result<Value, String> {
        self.request(
            reqwest::Method::POST,
            &["v1", "profiles", workload, "start"],
            engagement,
        )
        .await
    }

    async fn stop(&self, workload: &str) -> Result<Value, String> {
        self.request(
            reqwest::Method::POST,
            &["v1", "profiles", workload, "stop"],
            None,
        )
        .await
    }

    async fn cleanup(&self, engagement: &str) -> Result<Value, String> {
        self.request(
            reqwest::Method::POST,
            &["v1", "engagements", engagement, "cleanup"],
            None,
        )
        .await
    }
}

fn engagement(context: Option<&Value>) -> Option<String> {
    let config = context.and_then(Value::as_object).and_then(|value| {
        value
            .get("configurable")
            .map(Value::as_object)
            .unwrap_or(Some(value))
    });
    let configured = config
        .and_then(|value| value.get("engagement_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    configured.or_else(|| {
        std::env::var("DECEPTICON_ENGAGEMENT")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn workload(args: &Map<String, Value>) -> Result<&str, String> {
    let name = args
        .get("workload")
        .and_then(Value::as_str)
        .ok_or("workload is required")?;
    if name.is_empty()
        || name.len() > 63
        || (!name.as_bytes()[0].is_ascii_lowercase() && !name.as_bytes()[0].is_ascii_digit())
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(
            "workload must be a catalog name using lowercase letters, digits, or hyphens".into(),
        );
    }
    Ok(name)
}

fn output(tool: &str, result: Result<Value, String>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => json!({
            "is_error": true,
            "tool": tool,
            "cause": error,
            "recovery": "Check the opscontrol daemon, its workload allowlist, and the launcher logs."
        }).to_string(),
    }
}

pub fn tools(client: Arc<OpsClient>) -> Vec<ToolRef> {
    let start_client = client.clone();
    let start = tool_fn(
        "ops_start",
        "Start an allowlisted workload before dispatching the specialist that needs it. The current engagement is attached automatically.",
        json!({"type":"object","properties":{"workload":{"type":"string"}},"required":["workload"]}),
        move |args, runtime| {
            let client = start_client.clone();
            async move {
                let result = match workload(&args) {
                    Ok(name) => client.start(name, engagement(runtime.ctx.context()).as_deref()).await,
                    Err(error) => Err(error),
                };
                Ok::<_, Fail>(output("ops_start", result))
            }
        },
    ).into_ref();
    let stop_client = client.clone();
    let stop = tool_fn(
        "ops_stop",
        "Stop a workload after no pending specialist objective needs it.",
        json!({"type":"object","properties":{"workload":{"type":"string"}},"required":["workload"]}),
        move |args, _runtime| {
            let client = stop_client.clone();
            async move {
                let result = match workload(&args) { Ok(name) => client.stop(name).await, Err(error) => Err(error) };
                Ok::<_, Fail>(output("ops_stop", result))
            }
        },
    ).into_ref();
    let cleanup_client = client.clone();
    let cleanup = tool_fn(
        "ops_cleanup_engagement",
        "Stop workloads tagged with the current engagement at engagement close.",
        json!({"type":"object","properties":{}}),
        move |_args, runtime| {
            let client = cleanup_client.clone();
            async move {
                let result = match engagement(runtime.ctx.context()) {
                    Some(name) => client.cleanup(&name).await,
                    None => Err(
                        "missing_engagement_id: the launcher must set configurable.engagement_name"
                            .into(),
                    ),
                };
                Ok::<_, Fail>(output("ops_cleanup_engagement", result))
            }
        },
    )
    .into_ref();
    let status = tool_fn(
        "ops_status",
        "List workloads when the operator asks or a notification may have been lost. Do not poll for startup.",
        json!({"type":"object","properties":{}}),
        move |_args, _runtime| {
            let client = client.clone();
            async move {
                let result = async {
                    let health = client.health().await?;
                    let workloads = client.profiles().await?;
                    Ok(json!({"backend": health.get("backend"), "allowlist": health.get("allowlist").cloned().unwrap_or(json!([])), "workloads": workloads}))
                }.await;
                Ok::<_, Fail>(output("ops_status", result))
            }
        },
    ).into_ref();
    vec![start, stop, cleanup, status]
}

#[derive(Default)]
struct TransitionState {
    last: HashMap<String, (String, String)>,
}

pub struct OpsNotificationMiddleware {
    client: Arc<OpsClient>,
    transitions: Mutex<TransitionState>,
    poll_timeout: Duration,
}

impl OpsNotificationMiddleware {
    pub fn new(client: Arc<OpsClient>) -> Self {
        Self {
            client,
            transitions: Mutex::new(TransitionState::default()),
            poll_timeout: OPS_POLL_TIMEOUT,
        }
    }

    async fn poll(&self, engagement: &str) -> Option<String> {
        let profiles = self.client.profiles().await.ok()?;
        let mut transitions = self.transitions.lock().ok()?;
        let mut blocks = Vec::new();
        for record in profiles.iter().filter_map(Value::as_object) {
            let Some(name) = record.get("workload").and_then(Value::as_str) else {
                continue;
            };
            let Some(state) = record.get("state").and_then(Value::as_str) else {
                continue;
            };
            if record.get("engagement_id").and_then(Value::as_str) != Some(engagement) {
                continue;
            }
            let previous = transitions
                .last
                .insert(name.to_owned(), (engagement.to_owned(), state.to_owned()))
                .and_then(|(owner, previous)| (owner == engagement).then_some(previous));
            if previous.as_deref() == Some(state)
                || !matches!(state, "running" | "stopped" | "unknown")
            {
                continue;
            }
            let since = record
                .get("since")
                .and_then(Value::as_str)
                .unwrap_or_default();
            blocks.push(format!(
                "- workload={name:?} state={}->{state} engagement={engagement} since={since}",
                previous.as_deref().unwrap_or("new")
            ));
        }
        if blocks.is_empty() {
            None
        } else {
            Some(format!(
                "<system-reminder>\nWorkload state transitions delivered by the opscontrol daemon. Do not call ops_status to re-confirm:\n{}\n</system-reminder>",
                blocks.join("\n")
            ))
        }
    }
}

impl Middleware for OpsNotificationMiddleware {
    fn name(&self) -> String {
        "OpsControlNotificationMiddleware".into()
    }

    fn has_before_model(&self) -> bool {
        true
    }

    fn before_model<'a>(
        &'a self,
        _state: &'a Map<String, Value>,
        ctx: &'a NodeCtx,
    ) -> Fut<'a, Result<HookOut, Fail>> {
        Box::pin(async move {
            let Some(engagement) = engagement(ctx.context()) else {
                return Ok(None);
            };
            let reminder = tokio::time::timeout(self.poll_timeout, self.poll(&engagement))
                .await
                .ok()
                .flatten();
            Ok(reminder
                .map(|body| vec![("messages".into(), json!([messages::human(&body, None)]))]))
        })
    }

    fn has_wrap_model_call(&self) -> bool {
        true
    }

    fn wrap_model_call<'a>(
        &'a self,
        mut request: ModelCall,
        next: Next<'a>,
    ) -> Fut<'a, Result<ModelResult, Fail>> {
        Box::pin(async move {
            let mut blocks = content_blocks(request.system.as_ref());
            blocks.push(json!({"type":"text","text": POLICY}));
            request.system = Some(system_message(json!(blocks)));
            next.run(request).await
        })
    }
}

#[cfg(test)]
mod tests;
