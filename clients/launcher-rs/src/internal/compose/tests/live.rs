//! Tests against a real container runtime. Each runs only when its variable
//! is set, on a host whose containers are disposable.

use std::net::TcpListener;
use std::time::Duration;

use super::*;

/// Removes the containers also when the test fails.
struct Stack(Compose);

impl Drop for Stack {
    fn drop(&mut self) {
        if let Err(err) = self.0.down() {
            eprintln!("remove disposable containers: {err}");
        }
    }
}

fn enabled(name: &str) -> bool {
    let enabled = std::env::var(name).is_ok_and(|value| value == "1");
    if !enabled {
        eprintln!("skipped: set {name}=1 on a disposable host");
    }
    enabled
}

fn stack(home: &Path, yaml: &str, env: &str, runtime: Runtime) -> Stack {
    let compose = Compose {
        home: home.to_path_buf(),
        compose_file: home.join("compose.yml"),
        env_file: home.join(".env"),
        runtime,
        ..Compose::default()
    };
    std::fs::write(&compose.compose_file, yaml).unwrap();
    std::fs::write(&compose.env_file, env).unwrap();
    Stack(compose)
}

#[test]
fn live_podman_compose_up_down() {
    if !enabled("PODMAN_LIVE") {
        return;
    }
    let mut env = TestEnv::lock();
    let project = format!("decepticon-podman-{}", std::process::id());
    env.set("DECEPTICON_CONTAINER_RUNTIME", "podman")
        .set("DECEPTICON_COMPOSE_PROJECT", project)
        .set("DECEPTICON_STARTUP_TIMEOUT_SECONDS", "45");
    let home = tempfile::tempdir().unwrap();
    let yaml = "services:\n  cli:\n    image: docker.io/library/busybox:1.36\n    command: [\"sh\", \"-c\", \"sleep 60\"]\n    profiles: [\"cli\"]\n";
    let mut stack = stack(home.path(), yaml, "", runtime::detect().unwrap());
    stack.0.up(&["cli"]).unwrap();
    let rows = stack.0.ps_json().unwrap();
    assert_eq!(rows.len(), 1);
    let service: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(service["State"], "running");
}

const NEO4J_STAND_IN: &str = r#"services:
  neo4j:
    image: ghcr.io/bittersecurity/decepticon-langgraph:1.6.0
    entrypoint: ["python", "-m", "http.server", "7474"]
    ports:
      - "127.0.0.1:${NEO4J_HTTP_PORT:-7474}:7474"
    healthcheck:
      test: ["CMD", "python", "-c", "import urllib.request; urllib.request.urlopen('http://localhost:7474')"]
      interval: 1s
      timeout: 3s
      retries: 20
"#;

#[test]
fn live_docker_port_recovery() {
    if !enabled("DECEPTICON_LIVE_PORT_TEST") {
        return;
    }
    let mut env = TestEnv::lock();
    env.set(
        "DECEPTICON_COMPOSE_PROJECT",
        "decepticon-port-recovery-test",
    )
    .set("DECEPTICON_STACK_NAME", "port-recovery-test")
    .set("NEO4J_HTTP_PORT", "7474");
    // Fails when another program listens there, which serves the test as well.
    let _occupied = TcpListener::bind("127.0.0.1:7474");
    let home = tempfile::tempdir().unwrap();
    let docker = Runtime {
        name: "docker".to_string(),
        bin: "docker".to_string(),
        compose_args: vec!["compose".to_string()],
        ..Runtime::default()
    };
    let mut stack = stack(
        home.path(),
        NEO4J_STAND_IN,
        "NEO4J_HTTP_PORT=7474\n",
        docker,
    );
    let none: [&str; 0] = [];
    stack.0.up(&none).unwrap();
    let path = stack.0.env_file.clone();
    let saved = || config::load_env(&path).unwrap()["NEO4J_HTTP_PORT"].clone();
    let port = saved();
    assert_ne!(port, "7474");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let response = client
        .get(format!("http://127.0.0.1:{port}"))
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    stack.0.up(&none).unwrap();
    assert_eq!(saved(), port);
}
