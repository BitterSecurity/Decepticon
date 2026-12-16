//! Quantum tools for the browser runner inside an admitted engagement sandbox.

use std::sync::{Arc, OnceLock};

use quantum_agent_harness::backends::Fut;
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::sandbox::client::{SandboxDaemonClient, normalize_workspace};
use crate::sandbox::local::LocalBindingResolver;
use crate::sandbox::shell::shell_quote;
use crate::sandbox::work::WorkToolScope;

const RUNNER: &str = "python3 -I -m decepticon_sandbox.browser call";
const SANDBOX_WORKSPACE: &str = "/workspace";
const DEFAULT_PROVIDER: &str = "obscura";
const BASE_TIMEOUT_S: i64 = 90;
const MAX_REQUEST_BYTES: usize = 256 * 1024;

type ClientResolver =
    Arc<dyn Fn(String) -> Fut<'static, Result<Arc<SandboxDaemonClient>, String>> + Send + Sync>;

#[derive(Clone, Deserialize)]
struct BrowserSpec {
    name: String,
    action: String,
    schema: Value,
    description: String,
}

fn specs() -> &'static [BrowserSpec] {
    static SPECS: OnceLock<Vec<BrowserSpec>> = OnceLock::new();
    SPECS.get_or_init(|| {
        serde_json::from_str(include_str!("../assets/browser_tool_specs.json"))
            .expect("checked-in Python browser tool contract")
    })
}

fn strip_nulls(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|_, value| !value.is_null());
            for value in fields.values_mut() {
                strip_nulls(value);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_nulls(item);
            }
        }
        _ => {}
    }
}

struct BrowserCall {
    action: String,
    provider: String,
    workspace: String,
    request: Vec<u8>,
    timeout: i64,
}

impl BrowserCall {
    fn parse(
        action: &str,
        provider: &str,
        mut args: Map<String, Value>,
        state: &Value,
    ) -> Result<Self, String> {
        let raw_workspace = state
            .get("workspace_path")
            .and_then(Value::as_str)
            .ok_or("browser tools require an explicit workspace_path")?;
        let workspace = normalize_workspace(Some(raw_workspace));
        if workspace != raw_workspace
            || workspace.split('/').any(|part| part == "." || part == "..")
        {
            return Err("browser tools require a canonical engagement workspace".into());
        }

        let timeout_s = args.get("timeout_s").and_then(Value::as_f64).unwrap_or(0.0);
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let timeout = BASE_TIMEOUT_S + (timeout_s + timeout_ms / 1000.0) as i64;
        let mut args_value = Value::Object(std::mem::take(&mut args));
        strip_nulls(&mut args_value);
        let args = args_value.as_object().expect("object remains an object");
        if matches!(action, "navigate" | "tab_new")
            && let Some(url) = args.get("url")
        {
            let valid = url.as_str().is_some_and(|url| {
                url.to_ascii_lowercase().starts_with("http://")
                    || url.to_ascii_lowercase().starts_with("https://")
            });
            if !valid {
                return Err("url must be an absolute http(s) URL".into());
            }
        }
        let request = serde_json::to_vec(&json!({"action": action, "args": args}))
            .map_err(|error| format!("invalid browser request: {error}"))?;
        if request.len() > MAX_REQUEST_BYTES {
            return Err(format!(
                "browser request exceeds the {MAX_REQUEST_BYTES}-byte runner limit"
            ));
        }
        Ok(Self {
            action: action.into(),
            provider: provider.into(),
            workspace,
            request,
            timeout,
        })
    }

    fn command(&self) -> String {
        format!(
            "{RUNNER} --workspace {} --provider {} --request-stdin",
            shell_quote(SANDBOX_WORKSPACE),
            shell_quote(&self.provider)
        )
    }

    async fn execute(&self, resolver: &ClientResolver) -> String {
        self.execute_observed(resolver).await.0
    }

    async fn execute_observed(&self, resolver: &ClientResolver) -> (String, Option<Value>) {
        let client = match resolver(self.workspace.clone()).await {
            Ok(client) => client,
            Err(error) => {
                return (
                    format!("[browser {}] ERROR no_sandbox: {error}", self.action),
                    None,
                );
            }
        };
        let result = match client
            .execute_with_stdin(&self.command(), Some(self.timeout), &self.request)
            .await
        {
            Ok(result) => result,
            Err(error) => {
                return (
                    format!("[browser {}] ERROR transport: {error}", self.action),
                    None,
                );
            }
        };
        if result.truncated {
            return (
                format!(
                    "[browser {}] ERROR runner: sandbox output was truncated",
                    self.action
                ),
                None,
            );
        }
        if result.exit_code != Some(0) {
            return (
                last_json(&result.output)
                    .filter(|data| data.get("ok").and_then(Value::as_bool) == Some(false))
                    .map_or_else(
                        || {
                            format!(
                                "[browser {}] ERROR runner: sandbox command failed",
                                self.action
                            )
                        },
                        |data| format_result(&data),
                    ),
                None,
            );
        }
        match last_json(&result.output) {
            Some(data) => {
                let frame = frame_candidate(&self.action, &data).or_else(|| {
                    (self.action == "screenshot"
                        && data.get("ok").and_then(Value::as_bool) == Some(true))
                    .then(|| json!({"type":"browser_frame_unavailable"}))
                });
                (format_result(&data), frame)
            }
            None => (
                format!(
                    "[browser {}] ERROR runner: no result from sandbox runner\n{}",
                    self.action,
                    result
                        .output
                        .chars()
                        .rev()
                        .take(2000)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect::<String>()
                ),
                None,
            ),
        }
    }
}

fn frame_candidate(action: &str, data: &Value) -> Option<Value> {
    if action != "screenshot"
        || data.get("ok")?.as_bool() != Some(true)
        || data.get("provider")?.as_str() != Some("obscura")
    {
        return None;
    }
    let instance_id = data.get("instance_id")?.as_str()?;
    let artifact = data.get("artifacts")?.as_array()?.as_slice();
    if artifact.len() != 1
        || instance_id.len() != 32
        || !instance_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    let artifact = &artifact[0];
    let path = artifact.get("path")?.as_str()?;
    let sha256 = artifact.get("sha256")?.as_str()?;
    let bytes = artifact.get("bytes")?.as_u64()?;
    if !path.starts_with("/workspace/evidence/browser/")
        || path.len() > 1024
        || path.split('/').any(|part| part == "." || part == "..")
        || artifact.get("mime_type")?.as_str() != Some("image/png")
        || bytes == 0
        || bytes > 4 * 1024 * 1024
        || sha256.len() != 64
        || !sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    Some(
        json!({"type":"browser_frame_candidate","path":path,"sha256":sha256,"bytes":bytes,"instance_id":instance_id}),
    )
}

fn last_json(output: &str) -> Option<Value> {
    output.lines().rev().find_map(|line| {
        let line = line.trim();
        if line.starts_with('{') && line.ends_with('}') {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(Value::is_object)
        } else {
            None
        }
    })
}

fn field(data: &Value, name: &str) -> String {
    match data.get(name) {
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
        None => "None".into(),
    }
}

fn format_result(data: &Value) -> String {
    let head = format!(
        "[browser {} via {}]",
        field(data, "action"),
        field(data, "provider")
    );
    if data.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = data.get("error_code").map_or_else(
            || "error".into(),
            |v| match v {
                Value::String(s) => s.clone(),
                _ => v.to_string(),
            },
        );
        return format!(
            "{head} ERROR {code}: {}",
            data.get("error").map_or_else(String::new, |v| match v {
                Value::String(s) => s.clone(),
                _ => v.to_string(),
            })
        );
    }
    let mut parts = vec![format!("{head} OK")];
    if let Some(text) = data
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        parts.push(text.into());
    }
    if let Some(artifacts) = data.get("artifacts").and_then(Value::as_array) {
        for artifact in artifacts {
            parts.push(format!(
                "artifact: {} ({}, {} bytes, sha256={})",
                field(artifact, "path"),
                field(artifact, "mime_type"),
                field(artifact, "bytes"),
                field(artifact, "sha256")
            ));
        }
    }
    parts.join("\n")
}

fn tools_with_resolver(resolver: ClientResolver, provider: &str) -> Vec<ToolRef> {
    let provider = if provider.trim().is_empty() {
        DEFAULT_PROVIDER.to_owned()
    } else {
        provider.trim().to_ascii_lowercase()
    };
    if provider == "none" {
        return Vec::new();
    }
    specs()
        .iter()
        .map(|spec| {
            let resolver = resolver.clone();
            let action = spec.action.clone();
            let provider = provider.clone();
            tool_fn(
                &spec.name,
                &spec.description,
                spec.schema.clone(),
                move |args, runtime| {
                    let resolver = resolver.clone();
                    let action = action.clone();
                    let provider = provider.clone();
                    async move {
                        let call = BrowserCall::parse(&action, &provider, args, &runtime.state)
                            .map_err(|error| Fail::Py("ValueError", error))?;
                        let (text, frame) = call.execute_observed(&resolver).await;
                        if let Some(frame) = frame {
                            runtime.ctx.write(frame);
                        }
                        Ok(Value::String(text))
                    }
                },
            )
            .into_ref()
        })
        .collect()
}

/// Construct the Python-compatible browser tool surface for an admitted local host.
/// Provider `none` disables every browser tool.
pub fn admitted_browser_tools(resolver: Arc<LocalBindingResolver>, provider: &str) -> Vec<ToolRef> {
    let resolve: ClientResolver = Arc::new(move |workspace| {
        let resolver = resolver.clone();
        Box::pin(async move { Ok(resolver.resolve(&workspace).await?.daemon.clone()) })
    });
    tools_with_resolver(resolve, provider)
}

pub fn work_browser_tools(scope: WorkToolScope, provider: &str) -> Vec<ToolRef> {
    let resolve: ClientResolver = Arc::new(move |workspace| {
        let scope = scope.clone();
        Box::pin(async move { scope.daemon_for_workspace(&workspace) })
    });
    tools_with_resolver(resolve, provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::client::SessionRequest;
    use crate::sandbox::roe::{PolicyOptions, read_workspace_policy, sandbox_name};
    use crate::{AgentBuild, build_agent};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::sync::Mutex;

    #[test]
    fn screenshot_candidate_requires_structured_instance_and_bounded_png() {
        let valid = json!({"ok":true,"provider":"obscura","instance_id":"a".repeat(32),"artifacts":[{"path":"/workspace/evidence/browser/frame.png","mime_type":"image/png","bytes":64,"sha256":"b".repeat(64)}]});
        assert!(frame_candidate("screenshot", &valid).is_some());
        assert!(frame_candidate("navigate", &valid).is_none());
        let mut forged = valid.clone();
        forged["artifacts"][0]["path"] = "/workspace/evidence/browser/../secret".into();
        assert!(frame_candidate("screenshot", &forged).is_none());
        forged = valid.clone();
        forged["artifacts"][0]["bytes"] = (4 * 1024 * 1024 + 1).into();
        assert!(frame_candidate("screenshot", &forged).is_none());
    }

    #[tokio::test]
    #[ignore = "requires an OpenShell gateway and current-source Decepticon sandbox image"]
    async fn live_openshell_starts_browser_provider_through_stdin_bridge() {
        use std::{collections::HashMap, time::Duration};

        use openshell_sdk::{ClientConfig, DeleteOptions, OpenShellClient};

        let endpoint = std::env::var("DECEPTICON_OPENSHELL_ENDPOINT")
            .expect("set DECEPTICON_OPENSHELL_ENDPOINT");
        let image =
            std::env::var("DECEPTICON_OPENSHELL_IMAGE").expect("set DECEPTICON_OPENSHELL_IMAGE");
        let client = OpenShellClient::connect(ClientConfig::new(endpoint))
            .await
            .expect("connect to isolated OpenShell gateway");
        let fixture = tempfile::tempdir().expect("unique host workspace");
        std::fs::create_dir(fixture.path().join("plan")).expect("plan directory");
        std::fs::write(
            fixture.path().join("plan/roe.json"),
            br#"{"machine_enforcement":{"in_scope":["example.com"]}}"#,
        )
        .expect("explicitly scoped benign browser target");
        let path = fixture.path().to_str().expect("UTF-8 workspace path");
        let options = PolicyOptions::from_values(&HashMap::from([(
            "DECEPTICON_OSINT_EGRESS_HOSTS".into(),
            String::new(),
        )]))
        .expect("local policy options");
        let policy = read_workspace_policy(path, &options).expect("approved fixture policy");
        let name = sandbox_name(path, &policy.compiled.canonical_hash, &policy.approval_hash)
            .expect("sandbox name");
        let scoped = client.workspace("default");

        let result: Result<(), String> = async {
            let resolver = Arc::new(LocalBindingResolver::new(
                client.clone(),
                "default".into(),
                Some(image),
                options,
            )?);
            let host_path = path.to_owned();
            let resolved: ClientResolver = Arc::new(move |workspace| {
                let resolver = resolver.clone();
                let host_path = host_path.clone();
                Box::pin(async move {
                    if workspace != SANDBOX_WORKSPACE {
                        return Err("unexpected sandbox workspace".into());
                    }
                    Ok(resolver.resolve(&host_path).await?.daemon.clone())
                })
            });
            for (action, args) in [
                ("capabilities", json!({})),
                ("tab_list", json!({})),
                ("navigate", json!({"url":"https://example.com/"})),
                ("snapshot", json!({})),
            ] {
                let call = BrowserCall::parse(
                    action,
                    "obscura",
                    args.as_object().expect("browser arguments").clone(),
                    &json!({"workspace_path":SANDBOX_WORKSPACE}),
                )?;
                let output = call.execute(&resolved).await;
                if !output.starts_with(&format!("[browser {action} via obscura] OK")) {
                    return Err(format!("{action} failed: {output}"));
                }
                if action == "snapshot" && !output.contains("Example Domain") {
                    return Err(format!("browser snapshot lacks target page: {output}"));
                }
            }
            Ok(())
        }
        .await;

        let deletion = scoped
            .delete_sandbox(
                &name,
                DeleteOptions {
                    allow_missing: true,
                },
            )
            .await
            .expect("delete only fixture sandbox");
        scoped
            .wait_deleted(
                &name,
                Duration::from_secs(120),
                deletion.sandbox_id.as_deref(),
            )
            .await
            .expect("wait for fixture sandbox deletion");
        result.expect("admitted browser provider through stdin bridge");
    }

    struct FakeSession {
        response: Value,
        calls: Mutex<Vec<(String, Value, f64)>>,
    }

    impl SessionRequest for FakeSession {
        fn request<'a>(
            &'a self,
            path: &'a str,
            body: Value,
            timeout: f64,
        ) -> Fut<'a, Result<Value, String>> {
            self.calls
                .lock()
                .expect("calls")
                .push((path.into(), body, timeout));
            let response = self.response.clone();
            Box::pin(async move { Ok(response) })
        }
    }

    fn resolved(fake: Arc<FakeSession>) -> ClientResolver {
        let client = Arc::new(SandboxDaemonClient::with_request_transport(fake));
        Arc::new(move |_| {
            let client = client.clone();
            Box::pin(async move { Ok(client) })
        })
    }

    fn call(action: &str, args: Value) -> BrowserCall {
        BrowserCall::parse(
            action,
            "obscura",
            args.as_object().expect("args").clone(),
            &json!({"workspace_path":"/workspace/eng"}),
        )
        .expect("valid browser call")
    }

    #[test]
    fn exposes_all_python_browser_tools_and_disables_none_provider() {
        let expected = [
            "browser_navigate",
            "browser_back",
            "browser_forward",
            "browser_reload",
            "browser_snapshot",
            "browser_markdown",
            "browser_links",
            "browser_forms",
            "browser_search_text",
            "browser_click",
            "browser_fill",
            "browser_type_text",
            "browser_press",
            "browser_select",
            "browser_fill_form",
            "browser_scroll",
            "browser_wait",
            "browser_evaluate",
            "browser_network_list",
            "browser_console_list",
            "browser_cookies_get",
            "browser_cookie_set",
            "browser_cookies_clear",
            "browser_storage_export",
            "browser_storage_import",
            "browser_tab_new",
            "browser_tab_list",
            "browser_tab_switch",
            "browser_tab_close",
            "browser_screenshot",
            "browser_pdf",
            "browser_close",
            "browser_capabilities",
        ];
        let resolver: ClientResolver = Arc::new(|_| Box::pin(async { Err("unused".into()) }));
        let tools = tools_with_resolver(resolver.clone(), "obscura");
        assert_eq!(
            tools.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(tools.len(), 33);
        assert!(
            tools
                .iter()
                .all(|tool| tool.args_schema()["additionalProperties"] == false)
        );
        assert!(tools_with_resolver(resolver, " NONE ").is_empty());
    }

    #[tokio::test]
    async fn sends_browser_request_to_admitted_session_and_formats_artifact() {
        let fake = Arc::new(FakeSession {
            response: json!({
                "output":"runner log\n{\"action\":\"screenshot\",\"provider\":\"obscura\",\"ok\":true,\"text\":\"saved\",\"artifacts\":[{\"path\":\"/workspace/eng/a.png\",\"mime_type\":\"image/png\",\"bytes\":17,\"sha256\":\"abc\"}]}\n",
                "exit_code":0,"truncated":false
            }),
            calls: Mutex::new(Vec::new()),
        });
        let call = call("screenshot", json!({"width":1200,"height":null}));
        assert_eq!(
            call.execute(&resolved(fake.clone())).await,
            "[browser screenshot via obscura] OK\nsaved\nartifact: /workspace/eng/a.png (image/png, 17 bytes, sha256=abc)"
        );
        let calls = fake.calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/execute");
        assert_eq!(calls[0].1["timeout"], 90);
        assert_eq!(calls[0].2, 100.0);
        let command = calls[0].1["command"].as_str().expect("command");
        assert_eq!(
            command,
            "python3 -I -m decepticon_sandbox.browser call --workspace /workspace --provider obscura --request-stdin"
        );
        let request: Value = serde_json::from_slice(
            &STANDARD
                .decode(calls[0].1["stdin_b64"].as_str().expect("stdin"))
                .expect("base64"),
        )
        .expect("JSON request");
        assert_eq!(
            request,
            json!({"action":"screenshot","args":{"width":1200}})
        );
    }

    #[tokio::test]
    async fn uses_last_json_even_for_runner_error_exit_and_applies_timeout() {
        let fake = Arc::new(FakeSession {
            response: json!({"output":"diagnostic\n{\"action\":\"wait\",\"provider\":\"obscura\",\"ok\":false,\"error_code\":\"timeout\",\"error\":\"selector missing\"}\n", "exit_code":1, "truncated":false}),
            calls: Mutex::new(Vec::new()),
        });
        let call = call("wait", json!({"selector":"#ready", "timeout_s":1.5}));
        assert_eq!(call.timeout, 91);
        assert_eq!(
            call.execute(&resolved(fake.clone())).await,
            "[browser wait via obscura] ERROR timeout: selector missing"
        );
        assert_eq!(fake.calls.lock().expect("calls")[0].1["timeout"], 91);
    }

    #[tokio::test]
    async fn quantum_graph_invokes_named_browser_tool() {
        let fake = Arc::new(FakeSession {
            response: json!({"output":"{\"action\":\"back\",\"provider\":\"obscura\",\"ok\":true,\"text\":\"previous page\"}","exit_code":0,"truncated":false}),
            calls: Mutex::new(Vec::new()),
        });
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(
                        "browser_back",
                        json!({}),
                        "browser-1",
                    )],
                ),
                json!("Finished."),
            ])),
            role: "recon".into(),
            system_prompt: "Use the browser as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools_with_resolver(resolved(fake.clone()), "obscura"),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let state = json!({"workspace_path":"/workspace/eng","messages":[{"role":"user","content":"Go back"}]});
        let result = Arc::new(graph).invoke(state).await.expect("invoke");
        let reply = result.value["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("browser-1")
            })
            .expect("tool reply");
        assert!(
            messages::content_text(reply).contains("[browser back via obscura] OK\nprevious page")
        );
        assert_eq!(fake.calls.lock().expect("calls").len(), 1);
    }

    #[test]
    fn refuses_invalid_workspace_url_and_oversize_argument_before_resolution() {
        let args = json!({"url":"file:///etc/passwd"})
            .as_object()
            .expect("args")
            .clone();
        assert!(
            BrowserCall::parse(
                "navigate",
                "obscura",
                args,
                &json!({"workspace_path":"/workspace/eng"})
            )
            .is_err()
        );
        assert!(
            BrowserCall::parse(
                "back",
                "obscura",
                Map::new(),
                &json!({"workspace_path":"/workspace"})
            )
            .is_ok()
        );
        for workspace in ["/workspace/eng/../other", "/tmp/eng"] {
            assert!(
                BrowserCall::parse(
                    "back",
                    "obscura",
                    Map::new(),
                    &json!({"workspace_path":workspace})
                )
                .is_err()
            );
        }
        let accepted = json!({"expression":"x".repeat(MAX_REQUEST_BYTES - 64)});
        assert!(
            BrowserCall::parse(
                "evaluate",
                "obscura",
                accepted.as_object().expect("args").clone(),
                &json!({"workspace_path":"/workspace/eng"})
            )
            .is_ok()
        );
        let oversized = json!({"expression":"x".repeat(MAX_REQUEST_BYTES)});
        assert!(
            BrowserCall::parse(
                "evaluate",
                "obscura",
                oversized.as_object().expect("args").clone(),
                &json!({"workspace_path":"/workspace/eng"})
            )
            .is_err()
        );
    }

    #[test]
    fn removes_nested_nulls_in_form_fields_like_python_model_dump() {
        let call = call(
            "fill_form",
            json!({"fields":[{"ref":null,"selector":"#email","value":"a@example.com"}],"submit_ref":null}),
        );
        let request: Value = serde_json::from_slice(&call.request).expect("JSON request");
        assert!(request["args"]["fields"][0].get("ref").is_none());
        assert!(request["args"].get("submit_ref").is_none());
    }
}
