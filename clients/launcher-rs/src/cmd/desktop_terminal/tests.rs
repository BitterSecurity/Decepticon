use super::*;
use crate::cmd::testing::{desktop_env, overlay_text, recorded_overlay};

fn owner() -> DesktopTerminalOwner {
    DesktopTerminalOwner {
        workspace: "a".repeat(32),
        engagement: "b".repeat(32),
        run: "c".repeat(32),
        nonce: "d".repeat(64),
    }
}

#[test]
fn a_request_needs_the_complete_owner() {
    let mut env = desktop_env(&[("WORKSPACE_ID", "a".repeat(32))]);
    assert_eq!(desktop_terminal_request(), Ok(None));
    let refused = Err("invalid host terminal ownership".into());
    env.set("DECEPTICON_DESKTOP_RUN_ID", "c".repeat(32));
    assert_eq!(desktop_terminal_request(), refused);
    env.set("DECEPTICON_DESKTOP_ENGAGEMENT_ID", "b".repeat(32))
        .set("DECEPTICON_DESKTOP_TERMINAL_NONCE", "d".repeat(64));
    assert_eq!(desktop_terminal_request(), Ok(Some(owner())));
    env.set("DECEPTICON_DESKTOP_RUN_ID", "");
    assert_eq!(desktop_terminal_request(), refused);
    env.set("DECEPTICON_DESKTOP_RUN_ID", "c".repeat(32));
    for nonce in ["d".repeat(63) + "\n", "d".repeat(66), "g".repeat(64)] {
        env.set("DECEPTICON_DESKTOP_TERMINAL_NONCE", nonce);
        assert_eq!(desktop_terminal_request(), refused);
    }
}

#[test]
fn overlays_match_go() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let base = root.join("base.yml");
    std::fs::write(
        &base,
        "services:\n  litellm:\n    environment:\n      A: b\n  langgraph:\n    environment:\n      C: d\n",
    )
    .unwrap();
    for (name, base) in [
        ("terminal", None),
        ("terminal on base", Some(base)),
        ("terminal on missing base", Some(root.join("missing"))),
    ] {
        let written = write_desktop_terminal_overlay(root, base.as_deref(), &owner());
        #[cfg(unix)]
        if let Ok(path) = &written {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(
            overlay_text(written),
            recorded_overlay(name, root),
            "{name}"
        );
    }
}

#[test]
fn the_status_height_is_measured() {
    for (value, rows) in [("off", 0), ("on", 1), ("0", 0), ("2", 2), ("5", 5)] {
        assert_eq!(terminal_status_rows(value), Ok(rows), "{value}");
    }
    for value in ["", "6", "-1", "+1", "on\nother", "65536"] {
        assert!(terminal_status_rows(value).is_err(), "{value:?}");
    }
}

#[cfg(unix)]
mod receipt {
    use super::*;
    use crate::cmd::testing::fake_docker;
    use crate::internal::platform::testenv::TestEnv;

    const SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
case "$1" in inspect|exec) ;; *) exit 0 ;; esac
echo "$*" >> "$dir/calls"
case "$*" in
  inspect*) cat "$dir/inspect" ;;
  *has-session*) [ -f "$dir/session" ] ;;
  *show-options*) echo " on " ;;
esac
"#;

    fn sandbox(id: &str, running: bool, nonce: &str) -> String {
        let owner = owner();
        let labels: Vec<String> = owner
            .labels()
            .iter()
            .map(|(key, value)| {
                let value = if *key == "nonce" { nonce } else { value };
                format!(r#""io.decepticon.desktop.{key}":"{value}""#)
            })
            .collect();
        let labels = labels.join(",");
        format!(
            r#"{{"Id":"{id}","Config":{{"Labels":{{{labels}}}}},"State":{{"Running":{running}}}}}"#
        )
    }

    fn setup(dir: &Path) -> TestEnv {
        let mut env = desktop_env(&[] as &[(&str, &str)]);
        fake_docker(&mut env, dir, SCRIPT);
        env.set("DECEPTICON_STACK_NAME", " two ");
        env
    }

    #[test]
    fn the_session_of_the_owned_sandbox_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let _env = setup(dir.path());
        let id = "e".repeat(64);
        let inspected = format!("[{}]", sandbox(&id, true, &owner().nonce));
        std::fs::write(dir.path().join("inspect"), inspected).unwrap();
        let receipt = owner().receipt().unwrap();
        assert_eq!(
            serde_json::to_string(&receipt).unwrap(),
            format!(
                r#"{{"protocol":"owned-terminal-v1","run":"{}","container":"{id}","session":"main","statusRows":1}}"#,
                "c".repeat(32)
            )
        );
        std::fs::write(dir.path().join("session"), "").unwrap();
        owner().receipt().unwrap();
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        let inspect = "inspect --type container decepticon-two-sandbox\n";
        let exec = |command: &str| format!("exec {id} tmux {command}\n");
        let has = exec("has-session -t =main");
        let new = exec("new-session -d -s main -c /workspace");
        let status = exec("show-options -A -t =main: -v status");
        assert_eq!(
            calls,
            format!("{inspect}{has}{new}{status}{inspect}{has}{status}")
        );
    }

    #[test]
    fn another_sandbox_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _env = setup(dir.path());
        let (id, nonce) = ("e".repeat(64), owner().nonce);
        let own = sandbox(&id, true, &nonce);
        for (inspected, message) in [
            ("[]".to_owned(), "owned sandbox unavailable"),
            ("no JSON".to_owned(), "owned sandbox unavailable"),
            (format!("[{own},{own}]"), "owned sandbox unavailable"),
            (
                format!("[{}]", sandbox(&id, false, &nonce)),
                "owned sandbox unavailable",
            ),
            (
                format!("[{}]", sandbox(&id, true, "other")),
                "owned sandbox identity mismatch",
            ),
            (
                format!("[{}]", sandbox("short", true, &nonce)),
                "invalid sandbox identity",
            ),
        ] {
            std::fs::write(dir.path().join("inspect"), &inspected).unwrap();
            let refused = owner().receipt().unwrap_err().to_string();
            assert_eq!(refused, message, "{inspected}");
        }
    }
}
