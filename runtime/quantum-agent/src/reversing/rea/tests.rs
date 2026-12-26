use super::super::service::Service;
use super::*;
use crate::python_text::parity as text_parity;
use crate::python_tool::parity;

/// Accepts one connection, reads its request and closes without a reply.
async fn dropping_service() -> String {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("connection");
        let mut request = [0; 4096];
        let received = stream.read(&mut request).await.expect("request");
        assert!(received > 0, "no request arrived");
    });
    url
}

#[tokio::test]
async fn rea_tools_match_recorded_python_calls() {
    let recorded = include_str!("../../../fixtures/parity-units/rea.json");
    let recorded: Value = serde_json::from_str(recorded).expect("fixture");
    parity::assert_specs_match(&recorded, &tools());
    for case in recorded["cases"].as_array().expect("cases") {
        let response = &case["response"];
        let mut routes = json!({});
        for path in ["/health", "/find", "/call", "/pre/health"] {
            if response["status"].is_number() {
                routes[path] = response.clone();
            }
        }
        let service = Service::start(routes).await;
        let service_url = if response["drop"] == true {
            dropping_service().await
        } else {
            service.url.clone()
        };
        let url = case["url"].as_str().expect("url");
        let url = url.replace("<service>", &service_url);
        let base = Some(url.as_str()).filter(|url| !matches!(*url, "" | "unset"));
        let name = case["tool"].as_str().expect("tool");
        let args = with_defaults(name, &case["args"]);
        let reply = reply(base, name, &args).await;
        text_parity::assert_reply(case, "<unused>", reply);
        if response["drop"] != true {
            assert_eq!(service.requests(), case["requests"], "{}", case["name"]);
        }
    }
}

/// The arguments as the tool node passes them, with schema defaults filled in.
fn with_defaults(name: &str, args: &Value) -> Map<String, Value> {
    let tool = tools()
        .into_iter()
        .find(|tool| tool.name() == name)
        .expect("tool");
    quantum_agent_harness::quantum_agent_llm::schema::validate(tool.args_schema(), args)
        .expect("valid arguments")
}

#[tokio::test]
async fn graph_call_refuses_arguments_that_are_not_an_object() {
    let args = json!({"binary_path": "/workspace/a", "name": "t", "arguments_json": "[]"});
    let reply = parity::invoke_in_graph(tools(), "rea_call_tool", args, None).await;
    let expected = r#"{"error": "arguments_json must be a JSON object"}"#;
    assert!(reply.contains(expected), "{reply}");
}
