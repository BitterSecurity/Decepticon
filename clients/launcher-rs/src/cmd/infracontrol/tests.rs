use std::path::PathBuf;
use std::time::Duration;

use super::command;
use super::supervisor::{read_pid, wait_for_socket, write_compose_overlay};
use crate::internal::platform::testenv::TestEnv;

#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod managed;

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/infracontrol")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn the_compose_overlay_matches_the_go_launcher() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    write_compose_overlay().unwrap();
    let body = std::fs::read_to_string(home.path().join("docker-compose.opscontrol.yml")).unwrap();
    assert_eq!(body, golden("docker-compose.opscontrol.yml"));
    assert!(body.contains("${DECEPTICON_OPSCONTROL_SOCK_HOST}:/var/run/decepticon-ops.sock"));
    assert!(!body.contains("type: bind") && !body.contains("create_host_path"));
}

#[test]
fn a_malformed_pid_file_means_no_daemon() {
    let mut env = TestEnv::lock();
    let run = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_OPSCONTROL_RUN_DIR", run.path())
        .set("DECEPTICON_STACK_NAME", "");
    assert_eq!(read_pid(), (0, false));
    for (content, want) in [
        ("garbage", (0, false)),
        ("-1", (0, false)),
        ("0", (0, false)),
        ("2147483647", (i32::MAX, false)),
    ] {
        std::fs::write(run.path().join("opscontrol.pid"), content).unwrap();
        assert_eq!(read_pid(), want, "{content}");
    }
    let own = i32::try_from(std::process::id()).unwrap();
    std::fs::write(run.path().join("opscontrol.pid"), format!(" {own}\n")).unwrap();
    assert_eq!(read_pid(), (own, true));
}

#[test]
fn waiting_for_a_socket_ignores_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ops.sock");
    std::fs::write(&path, "").unwrap();
    let error = wait_for_socket(&path, Duration::from_millis(60)).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("socket {} did not appear within 0s", path.display())
    );
}
