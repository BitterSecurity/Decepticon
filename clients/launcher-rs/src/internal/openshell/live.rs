//! A test against a real Podman. It runs only when its variable is set, on a
//! host whose containers are disposable.

use std::process::{Command, Output};
use std::time::Duration;

use super::*;
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::http::{HttpClient, Request};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::runtime;

/// Values for the settings that the Compose file requires.
const REQUIRED: [(&str, &str); 8] = [
    ("LITELLM_MASTER_KEY", "live-test-fixture-master"),
    ("LITELLM_SALT_KEY", "live-test-fixture-salt"),
    ("POSTGRES_PASSWORD", "live-test-fixture-postgres"),
    ("NEO4J_PASSWORD", "live-test-fixture-neo4j"),
    ("BHCE_POSTGRES_PASSWORD", "live-test-fixture-bhce-postgres"),
    ("BHCE_NEO4J_PASSWORD", "live-test-fixture-bhce-neo4j"),
    (
        "BHCE_DEFAULT_ADMIN_PASSWORD",
        "live-test-fixture-bhce-admin",
    ),
    ("BHCE_JWT_SIGNING_KEY", "live-test-fixture-bhce-jwt"),
];

/// The gateway alone, which is removed also when the test fails.
struct Gateway {
    home: tempfile::TempDir,
    profile: String,
}

impl Gateway {
    fn command(&self, program: &str) -> Command {
        let socket = go::getenv("OPENSHELL_COMPUTE_SOCK");
        let mut command = Command::new(program);
        command
            .current_dir(self.home.path())
            .env("DOCKER_HOST", format!("unix://{socket}"))
            .envs(REQUIRED);
        command
    }

    /// Runs Compose through the Docker client against Podman's socket.
    fn compose(&self, args: &[&str]) -> std::io::Result<Output> {
        self.command("docker")
            .args(["compose", "-p", "dcp-w1-live", "--profile", &self.profile])
            .args(args)
            .output()
    }

    fn logs(&self) -> String {
        let mut command = self.command("podman");
        let output = command
            .args(["logs", "decepticon-openshell-gateway"])
            .output();
        text(&output.unwrap())
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        if let Err(err) = self.compose(&["down"]) {
            eprintln!("remove the gateway: {err}");
        }
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&[output.stdout.as_slice(), &output.stderr].concat()).into_owned()
}

/// Asks for up to a minute. On failure it returns the last observation.
fn wait_until_healthy() -> std::result::Result<(), String> {
    let client = HttpClient::new(Duration::from_secs(3));
    let request = Request::get("http://127.0.0.1:28081/readyz");
    let mut last = String::new();
    for _ in 0..60 {
        last = match client.send(&Context::background(), &request, 1 << 20) {
            Ok(response) if response.status == 200 && response.text().contains("healthy") => {
                return Ok(());
            }
            Ok(response) => response.text().to_string(),
            Err(failure) => Error::from(failure).to_string(),
        };
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(last)
}

#[test]
fn live_prepare_gateway_podman() {
    if go::getenv("OPENSHELL_LIVE") != "1" || go::look_path("podman").is_err() {
        eprintln!("skipped: set OPENSHELL_LIVE=1 on a disposable host with podman");
        return;
    }
    let mut env = TestEnv::lock();
    for (name, _) in REQUIRED {
        env.unset(name);
    }
    let home = tempfile::tempdir().unwrap();
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker-compose.yml");
    std::fs::copy(repository, home.path().join("docker-compose.yml")).unwrap();
    std::fs::write(home.path().join(".env"), "").unwrap();
    let runtime = runtime::detect().unwrap();
    if runtime.name != "podman" {
        eprintln!("skipped: the detected runtime is {}", runtime.name);
        return;
    }
    let (profile, _) = prepare_gateway(home.path(), &runtime).unwrap();
    let profile = profile.to_string();
    let gateway = Gateway { home, profile };
    let output = gateway.compose(&["up", "-d", "openshell-gateway"]).unwrap();
    assert!(output.status.success(), "{}", text(&output));
    if let Err(last) = wait_until_healthy() {
        panic!("not healthy: {last}\n{}", gateway.logs());
    }
    let logs = gateway.logs();
    assert!(
        logs.contains("compute driver") && logs.contains("podman"),
        "{logs}"
    );
}
