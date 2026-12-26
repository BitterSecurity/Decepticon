use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::cmd::testing::{overlay_text, recorded_overlay};

struct Registration {
    /// Short, because a socket path has a length limit.
    home: TempDir,
    descriptor: PathBuf,
    _socket: UnixListener,
}

fn document() -> Value {
    json!({
        "protocol": "owned-browser-v1", "engagement_id": "fixture", "run_id": "run-1",
        "epoch": "a".repeat(64), "endpoint": "http://127.0.0.1:1", "transport": "unix",
        "bootstrap_token": "b".repeat(64),
        "expires_at_ms": Utc::now().timestamp_millis() + 59000,
        "host_commit": "c".repeat(40),
    })
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn write_private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    chmod(path, 0o600);
}

fn register() -> Registration {
    let home = tempfile::Builder::new()
        .prefix("browser-")
        .tempdir()
        .unwrap();
    let run = home.path().join("run");
    std::fs::create_dir(&run).unwrap();
    let descriptor = run.join("browser.json");
    write_private(&descriptor, &document().to_string());
    Registration {
        _socket: UnixListener::bind(run.join("browser.sock")).unwrap(),
        descriptor,
        home,
    }
}

impl Registration {
    fn overlay(&self) -> Result<PathBuf> {
        write_desktop_browser_overlay(self.home.path(), &self.descriptor, "fixture", None)
    }

    fn refusal(&self) -> String {
        self.overlay().unwrap_err().to_string()
    }
}

#[test]
fn only_the_agent_gets_the_browser() {
    let registration = register();
    let home = registration.home.path();
    let base = home.join("base.yml");
    let before = "services:\n  litellm:\n    environment:\n      DECEPTICON_MODEL: m\n  langgraph:\n    environment:\n      DECEPTICON_MODEL: m\n";
    std::fs::write(&base, before).unwrap();
    let path =
        write_desktop_browser_overlay(home, &registration.descriptor, "fixture", Some(&base));
    let path = path.unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let text = std::fs::read_to_string(path).unwrap();
    let run = home.join("run");
    let run = run.display();
    let mount = |name: &str| {
        format!(
            "      - type: bind\n        source: \"{run}/{name}\"\n        target: /run/decepticon/{name}\n        read_only: true\n"
        )
    };
    let mounts = mount("browser.json") + &mount("browser.sock");
    assert_eq!(text, format!("{before}    volumes:\n{mounts}"));
}

#[test]
fn a_home_behind_a_link_is_accepted() {
    let registration = register();
    let parent = tempfile::tempdir().unwrap();
    let alias = parent.path().join("owned");
    symlink(registration.home.path(), &alias).unwrap();
    let source = alias.join("run/browser.json");
    write_desktop_browser_overlay(&alias, &source, "fixture", None).unwrap();
}

#[test]
fn an_unauthorized_descriptor_is_refused() {
    let mut registration = register();
    let direct = "UNAUTHORIZED_ADAPTER: descriptor must be a direct private Local run file";
    let invalid = "UNAUTHORIZED_ADAPTER: invalid descriptor file";
    chmod(&registration.descriptor, 0o640);
    assert_eq!(registration.refusal(), invalid);
    chmod(&registration.descriptor, 0o600);
    registration.overlay().unwrap();

    let document = std::fs::read_to_string(&registration.descriptor).unwrap();
    write_private(&registration.descriptor, &format!("{document:<16384}"));
    registration.overlay().unwrap();
    write_private(&registration.descriptor, &format!("{document:<16385}"));
    assert_eq!(registration.refusal(), invalid);

    let home = registration.home.path().to_path_buf();
    let link = home.join("run/link.json");
    symlink(&registration.descriptor, &link).unwrap();
    let outside = home.join("browser.json");
    write_private(&outside, &document);
    for path in [link, outside, home.join("run/missing.json")] {
        registration.descriptor = path;
        assert_eq!(registration.refusal(), direct);
    }
}

#[test]
fn a_descriptor_must_match_and_be_current() {
    let registration = register();
    let mismatch = "INCOMPATIBLE_RUNTIME: browser registration mismatch or expiry";
    let malformed = "INCOMPATIBLE_RUNTIME: malformed browser descriptor";
    let now = Utc::now().timestamp_millis();
    for (key, value, message) in [
        ("protocol", json!("owned-browser-v2"), mismatch),
        ("engagement_id", json!("other"), mismatch),
        ("run_id", json!(""), mismatch),
        ("run_id", json!("a/b"), mismatch),
        ("run_id", json!("r".repeat(129)), mismatch),
        ("epoch", json!("A".repeat(64)), mismatch),
        ("endpoint", json!("http://127.0.0.1:2"), mismatch),
        ("transport", json!("tcp"), mismatch),
        ("bootstrap_token", json!("b".repeat(63)), mismatch),
        ("host_commit", json!("c".repeat(41)), mismatch),
        ("expires_at_ms", json!(now - 1), mismatch),
        ("expires_at_ms", json!(now + 90000), mismatch),
        ("expires_at_ms", json!("soon"), malformed),
        ("extra", json!(1), malformed),
    ] {
        let mut changed = document();
        changed[key] = value.clone();
        write_private(&registration.descriptor, &changed.to_string());
        assert_eq!(registration.refusal(), message, "{key} {value}");
    }
    write_private(&registration.descriptor, "{}");
    assert_eq!(registration.refusal(), mismatch);
    write_private(&registration.descriptor, "{");
    assert_eq!(registration.refusal(), malformed);
    write_private(&registration.descriptor, &format!("{} {{}}", document()));
    assert_eq!(
        registration.refusal(),
        "INCOMPATIBLE_RUNTIME: trailing browser descriptor data"
    );
}

#[test]
fn the_browser_socket_must_exist() {
    let registration = register();
    let socket = registration.home.path().join("run/browser.sock");
    std::fs::remove_file(&socket).unwrap();
    let missing = "INCOMPATIBLE_RUNTIME: owned browser socket missing";
    assert_eq!(registration.refusal(), missing);
    std::fs::write(&socket, "").unwrap();
    assert_eq!(registration.refusal(), missing);
}

#[test]
fn overlays_and_errors_match_go() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let odd = root.join("a <b> & \"$c\"");
    let runs = odd.join("run/browser-runs");
    std::fs::create_dir_all(&runs).unwrap();
    chmod(&runs, 0o700);
    let base = root.join("base.yml");
    std::fs::write(
        &base,
        "services:\n  litellm:\n    environment:\n      A: b\n  langgraph:\n    environment:\n      C: d\n",
    )
    .unwrap();
    let directory =
        |source: &Path| write_desktop_browser_registrations_overlay(&odd, source, Some(&base));
    let single = |home: &Path| {
        write_desktop_browser_overlay(home, &home.join("run/browser.json"), "e", None)
    };
    for (name, written) in [
        ("browser runs", directory(&runs)),
        ("browser runs elsewhere", directory(&odd.join("run"))),
        ("browser without run directory", single(root)),
        ("browser without descriptor", single(&odd)),
    ] {
        assert_eq!(
            overlay_text(written),
            recorded_overlay(name, root),
            "{name}"
        );
    }
    chmod(&runs, 0o755);
    assert_eq!(
        directory(&runs).unwrap_err().to_string(),
        "UNAUTHORIZED_ADAPTER: invalid private registration directory"
    );
}
