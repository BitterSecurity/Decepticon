use std::sync::Mutex;

use axum::Router;
use axum::extract::Request;
use axum::http::header::AUTHORIZATION;
use tokio::net::TcpListener;

use super::*;
use crate::python_call::recorded;
use crate::python_tool::parity;

type Requests = Arc<Mutex<Vec<Value>>>;

/// A loopback service that records each request and gives one fixed reply.
async fn serve(response: &Value, requests: Requests) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    if response.is_null() {
        return port;
    }
    let status = StatusCode::from_u16(response["status"].as_u64().unwrap() as u16).unwrap();
    let reply = response["body"].as_str().unwrap().to_owned();
    let app = Router::new().fallback(move |request: Request| {
        let (requests, reply) = (requests.clone(), reply.clone());
        async move {
            let authorization = request.headers().get(AUTHORIZATION);
            let mut seen = json!({
                "path": request.uri().path(),
                "authorization": authorization.map(|value| value.to_str().unwrap()),
            });
            let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                .await
                .unwrap();
            seen["body"] = serde_json::from_slice(&body).unwrap();
            requests.lock().unwrap().push(seen);
            (status, reply)
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    port
}

fn scope() -> SkillScope {
    let prefixes = ["/skills/standard/recon/", "/skills/shared/"];
    SkillScope::new(prefixes.map(str::to_owned).to_vec(), "recon").unwrap()
}

#[tokio::test]
async fn skillogy_tools_match_recorded_python_calls() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/parity-units/skillogy.json")).unwrap();
    let client = SkillogyClient::new("http://127.0.0.1:9", None).unwrap();
    parity::assert_specs_match(&fixture, &tools(client, scope()));
    for case in fixture["cases"].as_array().unwrap() {
        let requests = Requests::default();
        let port = serve(&case["response"], requests.clone()).await;
        let key = case["api_key"].as_str().map(str::to_owned);
        let client = SkillogyClient::new(&format!("http://127.0.0.1:{port}/"), key).unwrap();
        let args = case["args"].as_object().unwrap();
        let result = match case["tool"].as_str().unwrap() {
            "find_skill" => find(&client, &scope(), args).await,
            _ => walk(&client, &scope(), args).await,
        };
        let mut actual = recorded::outcome(result);
        actual["requests"] = json!(*requests.lock().unwrap());
        assert_eq!(actual, case["expected"], "{}", case["name"]);
    }
}

#[test]
fn scope_must_name_restricted_skill_directories() {
    for prefixes in [
        vec![],
        vec!["/skills/"],
        vec!["/skills/a"],
        vec!["skills/a/"],
        vec!["/skills/a/../"],
        vec!["/skills/a/", "/etc/"],
    ] {
        let owned = prefixes.iter().map(ToString::to_string).collect();
        let result = SkillScope::new(owned, "recon");
        assert!(
            matches!(result, Err(Fail::Py("SkillogyScopeError", _))),
            "{prefixes:?}"
        );
    }
}

#[test]
fn role_tools_carry_the_role_scope() {
    let tools = tools_for_role("recon").unwrap();
    let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(names, ["find_skill", "traverse"]);
    assert!(tools_for_role("no-such-role").is_err());
}

#[tokio::test]
async fn graph_call_reaches_the_service_with_the_role_scope() {
    let requests = Requests::default();
    let response = json!({"status": 200, "body": "{\"rows\": [{\"key\": \"T1558\"}]}"});
    let port = serve(&response, requests.clone()).await;
    let client = SkillogyClient::new(&format!("http://127.0.0.1:{port}"), None).unwrap();
    let args = json!({"from_path": "/skills/standard/recon/web-recon/SKILL.md"});
    let reply = parity::invoke_in_graph(tools(client, scope()), "traverse", args, None).await;
    assert!(reply.contains("\"count\": 1"), "{reply}");
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[0]["body"]["allowed_path_prefixes"],
        json!(["/skills/standard/recon/", "/skills/shared/"])
    );
}
