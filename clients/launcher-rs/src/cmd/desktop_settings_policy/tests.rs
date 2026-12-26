use super::desktop_policy_overlay;
use crate::cmd::desktop_runtime::{DesktopModelRuntime, write_desktop_runtime_overlay};
use crate::cmd::testing::desktop_env;

const POLICY: &str = r#"{"Protocol_Version":1,"workspace_id":"w-1","engagement_id":"e.1","revision":18446744073709551615}"#;

/// The directories that Go was run in, with a name that needs escaping.
#[cfg(unix)]
fn directories(root: &std::path::Path) -> std::path::PathBuf {
    let odd = root.join("a <b> & \"$c\"");
    for dir in ["policy", "space/inner", "spacex", "empty"] {
        std::fs::create_dir_all(odd.join(dir)).unwrap();
    }
    for dir in ["policy", "spacex"] {
        std::fs::write(odd.join(dir).join("settings.json"), POLICY).unwrap();
    }
    std::os::unix::fs::symlink(odd.join("space/inner"), odd.join("link")).unwrap();
    std::os::unix::fs::symlink("nowhere", odd.join("dangling")).unwrap();
    odd
}

#[cfg(unix)]
#[test]
fn policies_match_go() {
    use crate::cmd::testing::recorded_overlay;
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let odd = directories(&root);
    let at = |path: &str| odd.join(path).to_str().unwrap().to_owned();
    for (name, key, value) in [
        ("valid", "WORKSPACE_ID", "w-1".to_owned()),
        ("beside the workspace", "POLICY_DIR", at("spacex")),
        ("inside the workspace", "POLICY_DIR", at("space/inner")),
        ("linked into the workspace", "POLICY_DIR", at("link")),
        ("without a file", "POLICY_DIR", at("empty")),
        ("relative", "POLICY_DIR", "policy".to_owned()),
        ("missing", "POLICY_DIR", at("no/such")),
        ("dangling", "POLICY_DIR", at("dangling")),
        ("a file", "POLICY_DIR", at("policy/settings.json")),
        ("missing workspace", "WORKSPACE", at("none")),
        ("bad owner", "WORKSPACE_ID", "a b".to_owned()),
        ("other owner", "WORKSPACE_ID", "w-2".to_owned()),
    ] {
        let mut env = desktop_env(&[
            ("POLICY_DIR", at("policy")),
            ("WORKSPACE", at("space")),
            ("WORKSPACE_ID", "w-1".to_owned()),
            ("ENGAGEMENT_ID", "e.1".to_owned()),
        ]);
        env.set(&format!("DECEPTICON_DESKTOP_{key}"), value);
        let text = match desktop_policy_overlay() {
            Ok(overlay) => overlay.to_string(),
            Err(err) => format!("error: {err}"),
        };
        assert_eq!(
            text,
            recorded_overlay(&format!("policy {name}"), &root),
            "{name}"
        );
    }
}

#[test]
fn only_the_agent_gets_the_policy() {
    let root = tempfile::tempdir().unwrap();
    let (custody, workspace) = (root.path().join("policy"), root.path().join("workspace"));
    std::fs::create_dir(&custody).unwrap();
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(custody.join("settings.json"), POLICY).unwrap();
    let _env = desktop_env(&[
        ("POLICY_DIR", custody.as_os_str()),
        ("WORKSPACE", workspace.as_os_str()),
        ("WORKSPACE_ID", "w-1".as_ref()),
        ("ENGAGEMENT_ID", "e.1".as_ref()),
    ]);
    let selected = DesktopModelRuntime {
        provider: "ollama".to_owned(),
        model: "ollama_chat/fixture".to_owned(),
        ..DesktopModelRuntime::default()
    };
    let path = write_desktop_runtime_overlay(root.path(), &selected).unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    let (proxy, agent) = text.split_once("  langgraph:\n").unwrap();
    assert!(!proxy.contains("POLICY"));
    let policy = desktop_policy_overlay().unwrap().to_string();
    assert!(agent.ends_with(&policy) && !policy.is_empty());
    // Mounting the file itself would hide a later replacement.
    assert!(!agent.contains("settings.json"));
}

#[test]
fn a_policy_of_another_owner_or_without_a_revision_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (custody, workspace) = (root.path().join("policy"), root.path().join("workspace"));
    std::fs::create_dir(&custody).unwrap();
    std::fs::create_dir(&workspace).unwrap();
    let _env = desktop_env(&[
        ("POLICY_DIR", custody.as_os_str()),
        ("WORKSPACE", workspace.as_os_str()),
        ("WORKSPACE_ID", "workspace".as_ref()),
        ("ENGAGEMENT_ID", "engagement".as_ref()),
    ]);
    let policy = |protocol, workspace, engagement, revision| {
        format!(
            r#"{{"protocol_version":{protocol},"workspace_id":"{workspace}","engagement_id":"{engagement}","revision":{revision}}}"#
        )
    };
    let valid = policy("1", "workspace", "engagement", "1");
    let padded = |length: usize| format!("{valid}{}", " ".repeat(length - valid.len()));
    for (document, admitted) in [
        (valid.clone(), true),
        (padded(256 * 1024), true),
        (padded(256 * 1024 + 1), false),
        (policy("1", "other", "engagement", "1"), false),
        (policy("1", "workspace", "other", "1"), false),
        (policy("2", "workspace", "engagement", "1"), false),
        (policy("1", "workspace", "engagement", "0"), false),
        (policy("1", "workspace", "engagement", "-1"), false),
        (policy("1", "workspace", "engagement", "1.5"), false),
    ] {
        std::fs::write(custody.join("settings.json"), &document).unwrap();
        let shown = &document[..document.len().min(120)];
        assert_eq!(desktop_policy_overlay().is_ok(), admitted, "{shown}");
    }
}
