use std::time::{Duration, Instant};

use super::*;
use crate::internal::platform::go::ErrorKind;
use crate::internal::platform::testenv::TestEnv;
#[cfg(unix)]
use crate::internal::platform::testenv::write_script;

const SOCKET: &str = "unix:///run/user/1000/podman/podman.sock";

fn podman() -> Runtime {
    Runtime {
        name: "podman".into(),
        docker_host: SOCKET.into(),
        ..Runtime::default()
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[cfg(unix)]
#[test]
fn detect_context_stops_stalled_engine_probe() {
    let dir = tempfile::tempdir().unwrap();
    write_script(dir.path(), "podman", "#!/bin/sh\n/bin/sleep 5\n");
    let mut env = TestEnv::lock();
    env.set("PATH", dir.path())
        .set("DECEPTICON_CONTAINER_RUNTIME", "podman");
    let ctx = Context::background().with_timeout(Duration::from_millis(50));
    let started = Instant::now();
    let err = detect_context(&ctx).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DeadlineExceeded);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[cfg(unix)]
#[test]
fn detect_podman_compose_wrapper_keeps_engine_binary() {
    let dir = tempfile::tempdir().unwrap();
    let engine = write_script(
        dir.path(),
        "podman",
        "#!/bin/sh\ncase \"$*\" in 'compose --help') exit 1 ;; esac\nexit 0\n",
    );
    let wrapper = write_script(dir.path(), "podman-compose", "#!/bin/sh\nexit 0\n");
    let mut env = TestEnv::lock();
    env.set("PATH", dir.path())
        .set("DECEPTICON_CONTAINER_RUNTIME", "podman");
    let runtime = detect().unwrap();
    assert_eq!(runtime.bin, wrapper.display().to_string());
    assert_eq!(runtime.container_bin(), engine.display().to_string());
    assert!(runtime.compose_args.is_empty());
}

#[test]
fn display_only_name() {
    let docker = Runtime {
        name: "docker".into(),
        ..Runtime::default()
    };
    assert_eq!(docker.to_string(), "docker");
}

#[test]
fn display_full_fields() {
    let runtime = Runtime {
        version: "5.2.0".into(),
        rootless: true,
        ..podman()
    };
    assert_eq!(
        runtime.to_string(),
        format!("podman · 5.2.0 · rootless · socket={SOCKET}")
    );
}

#[test]
fn apply_adds_docker_host_when_unset() {
    let got = podman().apply(strings(&["PATH=/usr/bin", "HOME=/home/op"]));
    assert_eq!(got[2], format!("DOCKER_HOST={SOCKET}"));
}

#[test]
fn apply_respects_existing_docker_host() {
    let env = strings(&["DOCKER_HOST=tcp://1.2.3.4:2375", "PATH=/usr/bin"]);
    assert_eq!(podman().apply(env.clone()), env);
}

#[test]
fn apply_no_op_when_no_docker_host() {
    let env = strings(&["PATH=/usr/bin"]);
    assert_eq!(Runtime::default().apply(env.clone()), env);
}

#[test]
fn detect_respects_invalid_override() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_CONTAINER_RUNTIME", "kubernetes");
    assert_eq!(
        detect().unwrap_err().to_string(),
        "DECEPTICON_CONTAINER_RUNTIME=\"kubernetes\" is not one of docker|podman|nerdctl"
    );
}

#[test]
fn podman_socket_finds_only_existing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = TestEnv::lock();
    env.set("XDG_RUNTIME_DIR", dir.path().join("missing"));
    assert!(!podman_socket().starts_with(&dir.path().display().to_string()));
    let socket = dir.path().join("podman");
    std::fs::create_dir(&socket).unwrap();
    std::fs::write(socket.join("podman.sock"), "").unwrap();
    env.set("XDG_RUNTIME_DIR", dir.path());
    assert_eq!(
        podman_socket(),
        socket.join("podman.sock").display().to_string()
    );
}
