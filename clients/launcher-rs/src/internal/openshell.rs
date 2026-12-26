//! Prepares the standing OpenShell gateway service (profile `openshell`) that
//! the default sandbox provider admits against.
//!
//! The launcher renders the gateway's TOML itself, because an installation has
//! only the Compose and LiteLLM files. The engine follows the container
//! runtime: rootless Podman with the user's socket and `--userns=keep-id`, or
//! otherwise Docker with the host socket.

use std::path::Path;

use super::platform::go;
use super::runtime::Runtime;

const DOCKER_TOML: &str = include_str!("openshell/gateway.docker.toml.tmpl");
const PODMAN_TOML: &str = include_str!("openshell/gateway.podman.toml.tmpl");

const DATA_PLACEHOLDER: &str = "@DATA@";
const ALLOW_UNAUTHENTICATED_PLACEHOLDER: &str = "@ALLOW_UNAUTHENTICATED@";

/// Set to 1, this opts a local development stack into unauthenticated
/// admission. Everything else keeps the gateway closed without a token.
pub const ALLOW_UNAUTHENTICATED_ENV: &str = "DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED";

/// The gateway's name on the Compose network. The supervisor on the host uses
/// the published loopback port instead.
const ENDPOINT: &str = "openshell-gateway:8080";

struct Gateway {
    template: &'static str,
    label: &'static str,
    data_dir: String,
    socket: String,
    podman_socket: String,
    user_namespace: &'static str,
    user: String,
}

/// Writes the gateway's configuration into `home` and exports the variables
/// that the Compose profile reads, so it has to run before Compose starts.
/// Returns the profile and a label for the boundary banner.
pub fn prepare_gateway(home: &Path, runtime: &Runtime) -> go::Result<(String, String)> {
    let gateway = match runtime.name.as_str() {
        "podman" => podman_gateway(home, runtime)?,
        _ => docker_gateway(),
    };
    let unauthenticated = go::getenv(ALLOW_UNAUTHENTICATED_ENV) == "1";
    let rendered = gateway
        .template
        .replace(DATA_PLACEHOLDER, &gateway.data_dir)
        .replace(
            ALLOW_UNAUTHENTICATED_PLACEHOLDER,
            &unauthenticated.to_string(),
        );
    let toml_path = go::join(&[home, Path::new("openshell-gateway.toml")]);
    go::write_file(&toml_path, rendered.as_bytes(), 0o600)
        .map_err(|err| err.wrap("write gateway toml"))?;

    for (name, value) in [
        ("DECEPTICON_OPENSHELL_ENDPOINT", ENDPOINT),
        ("OPENSHELL_COMPUTE_SOCK", &gateway.socket),
        ("OPENSHELL_PODMAN_SOCKET", &gateway.podman_socket),
        ("OPENSHELL_GATEWAY_TOML", &toml_path.to_string_lossy()),
        ("OPENSHELL_GATEWAY_USER", &gateway.user),
        ("OPENSHELL_GATEWAY_USERNS", gateway.user_namespace),
        ("OPENSHELL_DATA_DIR", &gateway.data_dir),
    ] {
        go::setenv(name, value);
    }

    let mut label = gateway.label.to_string();
    if unauthenticated {
        label.push_str(&format!(
            " (unauthenticated local-dev opt-in via {ALLOW_UNAUTHENTICATED_ENV}=1)"
        ));
    }
    Ok(("openshell".to_string(), label))
}

/// Compose creates the data directory as root, and the gateway runs as root.
fn docker_gateway() -> Gateway {
    Gateway {
        template: DOCKER_TOML,
        label: "Docker",
        data_dir: "/var/lib/openshell".to_string(),
        socket: "/var/run/docker.sock".to_string(),
        podman_socket: String::new(),
        user_namespace: "host",
        user: "0".to_string(),
    }
}

/// The gateway runs as this user and has to own the keys it writes, so its
/// data directory is in `home`.
fn podman_gateway(home: &Path, runtime: &Runtime) -> go::Result<Gateway> {
    let data_dir = go::join(&[home, Path::new("openshell")]);
    go::mkdir_all(data_dir.join("tls"), 0o700)
        .map_err(|err| err.wrap("create openshell data dir"))?;
    let socket = podman_socket(runtime).ok_or_else(|| {
        go::Error::new(
            "podman runtime selected but no Podman API socket found (start podman.socket)",
        )
    })?;
    Ok(Gateway {
        template: PODMAN_TOML,
        label: "Podman rootless (recommended)",
        data_dir: data_dir.to_string_lossy().into_owned(),
        podman_socket: socket.clone(),
        socket,
        user_namespace: "keep-id",
        user: process_user(),
    })
}

#[cfg(unix)]
fn process_user() -> String {
    let (uid, gid) = (rustix::process::getuid(), rustix::process::getgid());
    format!("{}:{}", uid.as_raw(), gid.as_raw())
}

/// What Go reports where users have no numbers.
#[cfg(not(unix))]
fn process_user() -> String {
    "-1:-1".to_string()
}

/// The socket that the runtime was detected with, or the usual rootless one.
fn podman_socket(runtime: &Runtime) -> Option<String> {
    let detected = runtime.docker_host.strip_prefix("unix://");
    if let Some(path) = detected.filter(|path| !path.is_empty()) {
        return Some(path.to_string());
    }
    let run_dir = go::getenv("XDG_RUNTIME_DIR");
    if run_dir.is_empty() {
        return None;
    }
    let path = go::join(&[&run_dir, "podman", "podman.sock"]);
    go::exists(&path).then(|| path.to_string_lossy().into_owned())
}

#[cfg(all(test, unix))]
mod live;
#[cfg(test)]
mod tests;
