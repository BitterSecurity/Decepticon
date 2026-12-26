use super::ghidra::{Config, reply};
use super::service::Service;
use super::*;
use crate::python_text::parity as text_parity;
use crate::python_tool::parity;

fn local_tools() -> Vec<ToolRef> {
    tools()
        .into_iter()
        .filter(|tool| tool.name().starts_with("bin_"))
        .collect()
}

#[test]
fn local_tools_match_recorded_python_calls() {
    parity::assert_matches(
        include_str!("../../fixtures/parity/reversing.json"),
        &local_tools(),
        call,
    );
}

#[test]
fn replies_match_python_text_exactly() {
    let recorded = include_str!("../../fixtures/parity-units/reversing.json");
    text_parity::assert_replies(recorded, |name, args| call(name, None, args));
}

#[cfg(unix)]
fn install_launcher(root: &Path, case: &Value) {
    use std::os::unix::fs::PermissionsExt;
    let Some(script) = case["headless"].as_str() else {
        return;
    };
    let support = root.join("support");
    std::fs::create_dir(&support).expect("support");
    let launcher = support.join("analyzeHeadless");
    std::fs::write(&launcher, script).expect("launcher");
    let mode = case["mode"].as_u64().expect("mode") as u32;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(mode)).expect("mode");
}

/// Replays the bridge over loopback HTTP and the headless launcher as a script.
#[cfg(unix)]
#[tokio::test]
async fn ghidra_tools_match_recorded_python_calls() {
    let recorded = include_str!("../../fixtures/parity-units/ghidra.json");
    let recorded: Value = serde_json::from_str(recorded).expect("fixture");
    parity::assert_specs_match(&recorded, &ghidra::tools());
    for case in recorded["cases"].as_array().expect("cases") {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().to_str().expect("path");
        install_launcher(directory.path(), case);
        let service = Service::start(case["routes"].clone()).await;
        let bridged = case["routes"]
            .as_object()
            .is_some_and(|map| !map.is_empty());
        let config = Config {
            install_dir: root.into(),
            mcp_url: if bridged {
                service.url.clone()
            } else {
                "http://127.0.0.1:9".into()
            },
            headless_timeout: case["timeout"].as_u64().expect("timeout"),
        };
        let name = case["tool"].as_str().expect("tool");
        let args = case["args"].as_object().expect("args");
        let reply = reply(&config, name, args)
            .await
            .map(|text| text.replace(&config.mcp_url, "<mcp>"));
        text_parity::assert_reply(case, root, reply);
        assert_eq!(service.requests(), case["requests"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn graph_calls_reach_local_and_ghidra_tools() {
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("a.bin");
    std::fs::write(&path, b"\x00asm\x01").expect("binary");
    let args = json!({"path": path.to_str().expect("path")});
    let reply = parity::invoke_in_graph(tools(), "bin_identify", args, None).await;
    assert!(reply.contains("\"format\": \"wasm\""), "{reply}");
    let args = json!({"binary": "b", "function": ""});
    let reply = parity::invoke_in_graph(tools(), "ghidra_decompile", args, None).await;
    assert!(reply.contains("invalid function name"), "{reply}");
}
