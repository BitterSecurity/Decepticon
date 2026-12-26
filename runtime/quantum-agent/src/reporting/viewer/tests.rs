use super::*;
use crate::python_call::recorded;
use crate::python_tool::parity;

async fn started(root: &Path) -> Value {
    let reply = start(root.to_str().unwrap(), "127.0.0.1", 0).await.unwrap();
    serde_json::from_str(&reply).unwrap()
}

async fn replay(case: &Value, root: &Path) -> Value {
    let viewer = started(root).await;
    let path = case["path"]
        .as_str()
        .unwrap()
        .replace("<token>", viewer["token"].as_str().unwrap());
    let text = case["body"].as_str().unwrap_or("");
    let body: Vec<u8> = if case["encoding"] == "latin-1" {
        text.chars().map(|ch| ch as u8).collect()
    } else {
        text.into()
    };
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .request(
            case["method"].as_str().unwrap().parse().unwrap(),
            format!("http://127.0.0.1:{}{path}", viewer["port"]),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    let header = |name: &str| response.headers()[name].to_str().unwrap().to_owned();
    let mut actual = json!({
        "status": response.status().as_u16(),
        "content_type": header("content-type"),
        "origin": header("access-control-allow-origin"),
    });
    actual["body"] = json!(response.text().await.unwrap());
    // Python drops the connection where this server answers with a 500.
    if case["expected"]["dropped"] == true {
        assert_eq!(actual["status"], 500, "{}", case["name"]);
        actual = json!({"dropped": true});
    }
    actual["files_after"] = recorded::files_after(root);
    actual
}

#[tokio::test]
async fn viewer_matches_recorded_python_responses() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../fixtures/parity-units/viewer.json")).unwrap();
    parity::assert_specs_match(&fixture, &tools());
    for case in fixture["cases"].as_array().unwrap() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("acme");
        fs::create_dir(&root).unwrap();
        recorded::write_files(&root, &case["files"]);
        let actual = replay(case, &root).await;
        assert_eq!(
            recorded::mask(&actual, root.to_str().unwrap()),
            case["expected"],
            "{}",
            case["name"]
        );
    }
}

#[tokio::test]
async fn hosts_that_are_not_loopback_are_refused() {
    for host in ["0.0.0.0", "", "192.0.2.1", "::"] {
        let reply = start("/workspace", host, 0).await.unwrap();
        assert!(reply.contains("only binds loopback"), "{host}: {reply}");
    }
    let port = start("/workspace", "127.0.0.1", 65_536).await;
    assert!(matches!(port, Err(Fail::Py("OverflowError", _))));
    let version_6 = start("/workspace", "::1", 0).await;
    assert!(matches!(version_6, Err(Fail::Py("gaierror", _))));
}

#[tokio::test]
async fn graph_call_starts_a_viewer_for_the_bound_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let name = "start_engagement_viewer";
    let reply = parity::invoke_in_graph(tools(), name, json!({}), Some(workspace.path())).await;
    let start = reply.find('{').unwrap();
    let end = reply.rfind('}').unwrap();
    let reply: Value = serde_json::from_str(&reply[start..=end]).unwrap();
    let keys: Vec<_> = reply.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["url", "host", "port", "token", "workspace"]);
    assert_eq!(reply["token"].as_str().unwrap().len(), 43);
    assert_eq!(reply["workspace"], workspace.path().to_str().unwrap());
    let unbound = parity::invoke_in_graph(tools(), name, json!({}), None).await;
    assert!(unbound.contains(UNBOUND), "{unbound}");
}
