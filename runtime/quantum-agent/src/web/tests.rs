use super::*;
use crate::{AgentBuild, build_agent};
use quantum_agent_harness::prelude::{
    BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type Call = (String, Vec<String>, u64);

fn executor(output: &str, calls: Arc<Mutex<Vec<Call>>>) -> WebExecutor {
    let output = output.to_owned();
    Arc::new(move |workspace, args, timeout| {
        calls.lock().unwrap().push((workspace, args, timeout));
        let output = output.clone();
        Box::pin(async move { Ok(output) })
    })
}

async fn invoke(name: &str, args: Value, tools: Vec<ToolRef>, workspace: &str) -> Value {
    let backend: BackendRef = Arc::new(StateBackend);
    let graph = build_agent(AgentBuild {
        model: Arc::new(GenericFakeChatModel::new([
            messages::ai("", None, &[messages::ToolCall::new(name, args, "web-1")]),
            json!("Finished."),
        ])),
        role: "recon".into(),
        system_prompt: "Use web tools as data.".into(),
        backend,
        subagents: vec![],
        tools,
        model_info: ModelInfo::default(),
        step_budget: None,
        budget: None,
        sandbox_notification: None,
        model_override: None,
        run_controls: None,
    })
    .expect("graph");
    Arc::new(graph)
        .invoke(json!({"messages":[{"role":"user","content":"Search"}],"workspace_path":workspace}))
        .await
        .expect("invoke")
        .value
}

fn tool_text(state: &Value) -> String {
    let reply = state["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("web-1"))
        .expect("tool reply");
    messages::content_text(reply)
}

#[test]
fn fixed_argv_keeps_untrusted_url_as_one_argument() {
    let url = "https://x.test/?q=';touch /tmp/out;#";
    let command = WebCommand::Fetch {
        url: url.into(),
        selector: "h1[title='hi']".into(),
        device: "desktop".into(),
        workspace: "/workspace/eng".into(),
    };
    assert_eq!(
        command.argv(),
        [
            "fetch",
            url,
            "--selector",
            "h1[title='hi']",
            "--device",
            "desktop"
        ]
    );
    assert!(!command.argv().iter().any(|part| part == "--workspace"));
}

#[test]
fn formats_public_web_results_without_engagement_roe_guidance() {
    let fetched = json!({"ok":true,"verdict":"strong_ok","final_url":"https://x.test/a","content":"hi","content_truncated":true});
    let output = fetch_output(Some(&fetched), "", "https://x.test/a");
    assert!(output.contains("[content truncated in the web tool result]"));
    assert!(!output.contains("/workspace/"));
    let ssrf = json!({"ok":false,"stop_reason":"ssrf_blocked","summary":"private IP"});
    let output = fetch_output(Some(&ssrf), "", "https://x.test/a");
    assert!(output.contains("Safety policy refused this destination"));
    assert!(!output.contains("Retry with"));
    let terminal = json!({"ok":false,"stop_reason":"not_found"});
    assert!(
        fetch_output(Some(&terminal), "", "https://x.test/a")
            .contains("TERMINAL (login/paywall/404)")
    );
}

#[test]
fn traced_ssrf_refusal_overrides_terminal_advice() {
    let refusal = json!({
        "ok": false,
        "stop_reason": "auth_required",
        "trace": [{"executor": "curl_cffi", "error": "ssrf_redirect_blocked:ip_blocked:127.0.0.1"}]
    });
    let output = fetch_output(Some(&refusal), "", "https://x.test/a");
    assert!(output.contains("Safety policy refused this destination"));
    assert!(!output.contains("TERMINAL (login/paywall/404)"));
    assert!(!output.contains("Retry with"));
}

#[tokio::test]
async fn graph_fetch_uses_public_web_executor_and_quarantines_output() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state = invoke(
        "web_fetch",
        json!({"url":"https://x.test/a","selector":"h1"}),
        web_tools_with_executor(executor(
            "noise\n{\"ok\":true,\"verdict\":\"strong_ok\",\"final_url\":\"https://x.test/a\",\"content\":\"<h1>hi</h1>\"}",
            calls.clone(),
        )),
        "/workspace/eng",
    )
    .await;
    let text = tool_text(&state);
    assert!(text.contains("web_fetch OK"));
    assert!(text.contains("hi"));
    assert!(text.contains("UNTRUSTED_TOOL_OUTPUT") || text.contains("untrusted_tool_output"));
    assert_eq!(
        *calls.lock().unwrap(),
        vec![(
            "/workspace/eng".into(),
            vec![
                "fetch".into(),
                "https://x.test/a".into(),
                "--selector".into(),
                "h1".into()
            ],
            90,
        )]
    );
}

#[tokio::test]
async fn search_runs_without_roe_and_keeps_provider_allowlist_in_engine() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state = invoke(
        "web_search",
        json!({"query":"a query"}),
        web_tools_with_executor(executor(
            "{\"provider\":\"duckduckgo\",\"count\":1,\"hits\":[{\"title\":\"A\",\"url\":\"https://a.test\"}]}",
            calls.clone(),
        )),
        "/workspace/eng",
    )
    .await;
    assert!(tool_text(&state).contains("1 results for 'a query'"));
    assert_eq!(
        *calls.lock().unwrap(),
        vec![(
            "/workspace/eng".into(),
            vec![
                "search".into(),
                "a query".into(),
                "--provider".into(),
                "duckduckgo".into()
            ],
            60,
        )]
    );
}

#[tokio::test]
async fn invalid_workspace_is_rejected_before_public_web_execution() {
    let executions = Arc::new(AtomicUsize::new(0));
    let seen = executions.clone();
    let fake: WebExecutor = Arc::new(move |_, _, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok("{}".into()) })
    });
    let state = invoke(
        "web_fetch",
        json!({"url":"https://x.test"}),
        web_tools_with_executor(fake),
        "/workspace/../other",
    )
    .await;
    assert!(tool_text(&state).contains("Invalid sandbox workspace path"));
    assert_eq!(executions.load(Ordering::SeqCst), 0);
}
