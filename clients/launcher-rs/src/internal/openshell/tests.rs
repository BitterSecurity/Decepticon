use std::path::Path;

use super::*;
use crate::internal::platform::testenv::TestEnv;

const EXPORTED: [&str; 8] = [
    "DECEPTICON_OPENSHELL_ENDPOINT",
    ALLOW_UNAUTHENTICATED_ENV,
    "OPENSHELL_COMPUTE_SOCK",
    "OPENSHELL_PODMAN_SOCKET",
    "OPENSHELL_GATEWAY_TOML",
    "OPENSHELL_GATEWAY_USER",
    "OPENSHELL_GATEWAY_USERNS",
    "OPENSHELL_DATA_DIR",
];

fn clean_env() -> TestEnv {
    let mut env = TestEnv::lock();
    for name in EXPORTED {
        env.unset(name);
    }
    env
}

fn runtime(name: &str, docker_host: &str) -> Runtime {
    Runtime {
        name: name.to_string(),
        docker_host: docker_host.to_string(),
        ..Runtime::default()
    }
}

fn assert_env(want: &[(&str, &str)]) {
    for (name, want) in want {
        assert_eq!(std::env::var(name).as_deref(), Ok(*want), "{name}");
    }
}

fn rendered(home: &Path) -> String {
    std::fs::read_to_string(home.join("openshell-gateway.toml")).unwrap()
}

#[test]
fn prepare_gateway_docker() {
    let _env = clean_env();
    let home = tempfile::tempdir().unwrap();
    let (profile, label) = prepare_gateway(home.path(), &runtime("docker", "")).unwrap();
    assert_eq!((profile.as_str(), label.as_str()), ("openshell", "Docker"));
    let toml_path = home.path().join("openshell-gateway.toml");
    assert_env(&[
        ("DECEPTICON_OPENSHELL_ENDPOINT", "openshell-gateway:8080"),
        ("OPENSHELL_COMPUTE_SOCK", "/var/run/docker.sock"),
        ("OPENSHELL_PODMAN_SOCKET", ""),
        ("OPENSHELL_GATEWAY_USER", "0"),
        ("OPENSHELL_GATEWAY_USERNS", "host"),
        ("OPENSHELL_DATA_DIR", "/var/lib/openshell"),
        ("OPENSHELL_GATEWAY_TOML", toml_path.to_str().unwrap()),
    ]);
    let toml = rendered(home.path());
    assert!(!toml.contains(DATA_PLACEHOLDER));
    assert!(!toml.contains(ALLOW_UNAUTHENTICATED_PLACEHOLDER));
    assert!(toml.contains(r#"compute_driver      = "docker""#));
    assert!(toml.contains("/var/lib/openshell/tls/jwt/signing.pem"));
    assert!(toml.contains("allow_unauthenticated_users = false"));
}

#[cfg(unix)]
#[test]
fn gateway_configuration_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let _env = clean_env();
    let home = tempfile::tempdir().unwrap();
    prepare_gateway(home.path(), &runtime("docker", "")).unwrap();
    let info = std::fs::metadata(home.path().join("openshell-gateway.toml")).unwrap();
    assert_eq!(info.permissions().mode() & 0o777, 0o600);
}

#[test]
fn prepare_gateway_allow_unauthenticated_opt_in() {
    let mut env = clean_env();
    let home = tempfile::tempdir().unwrap();
    env.set(ALLOW_UNAUTHENTICATED_ENV, "true");
    prepare_gateway(home.path(), &runtime("docker", "")).unwrap();
    assert!(rendered(home.path()).contains("allow_unauthenticated_users = false"));

    env.set(ALLOW_UNAUTHENTICATED_ENV, "1");
    let (_, label) = prepare_gateway(home.path(), &runtime("docker", "")).unwrap();
    assert_eq!(
        label,
        "Docker (unauthenticated local-dev opt-in via DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=1)"
    );
    assert!(rendered(home.path()).contains("allow_unauthenticated_users = true"));
}

#[cfg(unix)]
#[test]
fn prepare_gateway_podman() {
    let _env = clean_env();
    let home = tempfile::tempdir().unwrap();
    let socket = home.path().join("run/podman.sock");
    let socket = socket.to_str().unwrap();
    let runtime = runtime("podman", &format!("unix://{socket}"));
    let (profile, label) = prepare_gateway(home.path(), &runtime).unwrap();
    assert_eq!(profile, "openshell");
    assert_eq!(label, "Podman rootless (recommended)");
    let data_dir = home.path().join("openshell");
    assert_env(&[
        ("DECEPTICON_OPENSHELL_ENDPOINT", "openshell-gateway:8080"),
        ("OPENSHELL_COMPUTE_SOCK", socket),
        ("OPENSHELL_PODMAN_SOCKET", socket),
        ("OPENSHELL_GATEWAY_USERNS", "keep-id"),
        ("OPENSHELL_GATEWAY_USER", &process_user()),
        ("OPENSHELL_DATA_DIR", data_dir.to_str().unwrap()),
    ]);
    assert!(data_dir.join("tls").is_dir());
    let toml = rendered(home.path());
    assert!(toml.contains(r#"compute_driver      = "podman""#));
    assert!(toml.contains(&format!("{}/tls/jwt/signing.pem", data_dir.display())));
}

#[test]
fn podman_without_a_socket_is_refused() {
    let mut env = clean_env();
    let home = tempfile::tempdir().unwrap();
    env.set("XDG_RUNTIME_DIR", home.path());
    let err = prepare_gateway(home.path(), &runtime("podman", "")).unwrap_err();
    assert!(err.to_string().contains("no Podman API socket found"));

    std::fs::create_dir(home.path().join("podman")).unwrap();
    let socket = home.path().join("podman/podman.sock");
    std::fs::write(&socket, "").unwrap();
    prepare_gateway(home.path(), &runtime("podman", "tcp://x")).unwrap();
    assert_env(&[("OPENSHELL_COMPUTE_SOCK", socket.to_str().unwrap())]);
}
