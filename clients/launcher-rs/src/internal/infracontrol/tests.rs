use std::path::PathBuf;

mod allowlist;
mod bhce_admin;
mod bhce_digest;
mod cgroup;
#[cfg(unix)]
mod compose;
mod paths;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod server_socket;
mod service;
mod workspace;

/// A file that `go test` wrote from the original launcher.
fn golden(name: &str) -> String {
    let path = golden_path(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/infracontrol")
        .join(name)
}
