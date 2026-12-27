//! What the tests of several commands share.

use std::path::Path;

use crate::internal::platform::testenv::TestEnv;

const DESKTOP: [&str; 12] = [
    "PROVIDER",
    "MODEL",
    "API_KEY",
    "AUTH_FILE",
    "OLLAMA_BASE",
    "AGENT_IMAGE",
    "POLICY_DIR",
    "WORKSPACE",
    "WORKSPACE_ID",
    "ENGAGEMENT_ID",
    "RUN_ID",
    "TERMINAL_NONCE",
];

/// Only these variables of the desktop app are set.
pub fn desktop_env(pairs: &[(&str, impl AsRef<std::ffi::OsStr>)]) -> TestEnv {
    let mut env = TestEnv::lock();
    for name in DESKTOP {
        env.unset(&format!("DECEPTICON_DESKTOP_{name}"));
    }
    for (name, value) in pairs {
        env.set(&format!("DECEPTICON_DESKTOP_{name}"), value);
    }
    env
}

/// The `name` text of `desktop_overlays.json`, recorded from Go, with the
/// directory of the test in it.
pub fn recorded_overlay(name: &str, root: &Path) -> String {
    let golden = include_str!("../../tests/golden/cmd/desktop_overlays.json");
    let texts: serde_json::Value = serde_json::from_str(golden).unwrap();
    let text = texts[name].as_str().unwrap_or_else(|| panic!("{name}"));
    text.replace("<ROOT>", root.to_str().unwrap())
}

/// The file's text or the error, as the recorded overlays have it.
pub fn overlay_text(written: crate::internal::platform::go::Result<std::path::PathBuf>) -> String {
    match written {
        Ok(path) => std::fs::read_to_string(path).unwrap(),
        Err(err) => format!("error: {err}"),
    }
}

/// Puts a program called `docker` first on the path and selects it.
#[cfg(unix)]
pub fn fake_docker(env: &mut TestEnv, dir: &Path, script: &str) {
    crate::internal::platform::testenv::write_script(dir, "docker", script);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path));
    env.set("PATH", std::env::join_paths(dirs).unwrap())
        .set("DECEPTICON_CONTAINER_RUNTIME", "docker")
        .unset("DOCKER_HOST");
}
