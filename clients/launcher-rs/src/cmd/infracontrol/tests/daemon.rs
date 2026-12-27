use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};

use super::super::status::probe_health;
use super::super::supervisor::{spawn_daemon, stop_with, wait_for_socket};
use crate::internal::infracontrol::{DockerComposeBackend, ServiceManager, host_socket_path};
use crate::internal::platform::testenv::{TestEnv, write_script};
use crate::internal::runtime::Runtime;

const DAEMON_HOME: &str = "DECEPTICON_TEST_DAEMON_HOME";

/// Not a test of its own: the daemon the next test runs in a child process.
#[test]
fn daemon_process() {
    let Some(home) = std::env::var_os(DAEMON_HOME) else {
        return;
    };
    let home = Path::new(&home);
    super::super::daemon::run(|| {
        Ok(DockerComposeBackend::with_files(
            home.join("docker-compose.yml"),
            home.join(".env"),
            Runtime::default(),
        ))
    })
    .unwrap();
}

fn start_daemon(home: &Path) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "cmd::infracontrol::tests::daemon::daemon_process",
        ])
        .env(DAEMON_HOME, home)
        .env("DECEPTICON_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "DECEPTICON_STACK_NAME",
        "DECEPTICON_OPSCONTROL_RUN_DIR",
        "DECEPTICON_OPS_ALLOWLIST_EXTRA",
    ] {
        command.env_remove(name);
    }
    command.spawn().unwrap()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_daemon_serves_until_it_is_signalled() {
    for signal in [Signal::TERM, Signal::INT] {
        let home = tempfile::Builder::new().prefix("ops-").tempdir().unwrap();
        let run = home.path().join("run");
        let (socket, pid) = (run.join("ops.sock"), run.join("opscontrol.pid"));
        let mut child = start_daemon(home.path());
        wait_for_socket(&socket, Duration::from_secs(5)).unwrap();
        let health = probe_health(&socket).unwrap();
        assert!(
            health.starts_with("  {\n    \"allowlist\": [\n      \"ad\",\n"),
            "{health}"
        );
        assert!(
            health
                .ends_with("\n    ],\n    \"backend\": \"docker-compose\",\n    \"ok\": true\n  }"),
            "{health}"
        );
        assert_eq!(
            std::fs::read_to_string(&pid).unwrap(),
            child.id().to_string()
        );
        assert_eq!(
            (mode(&pid), mode(&run), mode(&socket)),
            (0o600, 0o700, 0o666)
        );
        let process = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        kill_process(process, signal).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "{status:?} {:?}", status.signal());
        assert!(!pid.exists() && !socket.exists());
    }
}

#[test]
fn an_unreachable_daemon_is_described_as_in_go() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ops.sock");
    let error = probe_health(&path).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "not reachable (Get \"http://opscontrol/v1/health\": dial unix {}: connect: \
             no such file or directory)",
            path.display()
        )
    );
}

#[test]
fn a_spawned_daemon_is_detached_and_logged() {
    let mut env = TestEnv::lock();
    let run = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_OPSCONTROL_RUN_DIR", run.path())
        .set("DECEPTICON_STACK_NAME", "");
    let log = run.path().join("opscontrol.pid.log");
    std::fs::write(&log, "earlier\n").unwrap();
    // The session id is field 6 of the stat file; a leader's equals its PID.
    let script = "#!/bin/sh\nread -r stat < /proc/self/stat\nset -- \"$@\" $stat\n\
                  echo \"$1 $2 child=$DECEPTICON_OPSCONTROL_CHILD leader=$(( $3 == $8 ))\"\n\
                  echo done >&2\n";
    let binary = write_script(run.path(), "decepticon", script);
    spawn_daemon(&binary).unwrap();
    let mut logged = String::new();
    for _ in 0..200 {
        logged = std::fs::read_to_string(&log).unwrap();
        if logged.ends_with("done\n") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let leader = i32::from(cfg!(target_os = "linux"));
    assert_eq!(
        logged,
        format!("earlier\ninfracontrol daemon child=1 leader={leader}\ndone\n")
    );
    let missing = run.path().join("missing");
    assert_eq!(
        spawn_daemon(&missing).unwrap_err().to_string(),
        format!(
            "infracontrol: spawn daemon: fork/exec {}: no such file or directory",
            missing.display()
        )
    );
}

#[test]
fn stop_terminates_a_spawned_daemon_and_removes_its_socket() {
    let mut env = TestEnv::lock();
    let run = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_OPSCONTROL_RUN_DIR", run.path())
        .set("DECEPTICON_STACK_NAME", "");
    stop_with(&ServiceManager::None).unwrap();
    let mut daemon = Command::new("sleep").arg("60").spawn().unwrap();
    std::fs::write(run.path().join("opscontrol.pid"), daemon.id().to_string()).unwrap();
    std::fs::write(host_socket_path(), "").unwrap();
    // Reaps the child, which otherwise stays visible as a zombie.
    let reaper = std::thread::spawn(move || daemon.wait().unwrap());
    stop_with(&ServiceManager::None).unwrap();
    assert_eq!(reaper.join().unwrap().signal(), Some(15));
    assert!(!host_socket_path().exists());
}
