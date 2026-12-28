//! Each case runs the command in a process of its own, against a server and a
//! `docker` that only this test provides.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::internal::platform::go::hex;
use crate::internal::platform::testenv::write_script;
use crate::internal::platform::testserver::{Reply, reply, serve};
use crate::internal::platform::{goarch, goos};

const COMPOSE: &str = "services: {}\n";
const MODELS: &str = "model_list: []\n";
const PAYLOAD: &str = "MZowned-update-fixture\n";
const SETTINGS: &str = "OPERATOR_SETTING=keep-me\nBHCE_POSTGRES_PASSWORD=owned-fixture-value\nBHCE_NEO4J_PASSWORD=owned-fixture-value\nBHCE_DEFAULT_ADMIN_PASSWORD=owned-fixture-value\nBHCE_JWT_SIGNING_KEY=owned-fixture-value\n";
const DOCKER: &str = r#"#!/bin/sh
printf '%s version=%s\n' "$*" "$DECEPTICON_VERSION" >> "$DECEPTICON_UPDATE_TEST_CALLS"
case "$*" in
  *pull*) exit PULL ;;
esac
exit 0
"#;

/// Not a test of its own: the other tests run it as the launcher.
#[test]
fn update_process() {
    if std::env::var_os("DECEPTICON_UPDATE_TEST_URL").is_none() {
        return;
    }
    let force = std::env::var("DECEPTICON_UPDATE_TEST_FORCE").is_ok();
    let args = ["update", "--force"].map(String::from);
    crate::cmd::root::run(&args[..if force { 2 } else { 1 }]);
}

#[derive(Default, Clone, Copy)]
struct Case {
    failure: &'static str,
    error: &'static str,
    force: bool,
    current: bool,
    install: bool,
    older: bool,
}

#[derive(Default)]
struct Requests {
    config: AtomicUsize,
    binary: AtomicUsize,
}

fn checksum(data: &str) -> String {
    hex(&Sha256::digest(data))
}

/// Written out, not taken from the updater, because these are the names that
/// releases have.
fn asset() -> String {
    let suffix = if goos() == "windows" { ".exe" } else { "" };
    format!("decepticon-{}-{}{suffix}", goos(), goarch())
}

fn release_server(case: Case, requests: &Arc<Requests>) -> String {
    let base: Arc<OnceLock<String>> = Arc::default();
    let (own_base, requests) = (Arc::clone(&base), Arc::clone(requests));
    let url = serve(move |request| {
        let base = own_base.get().map_or("", String::as_str);
        answer(
            case,
            &requests,
            base,
            request.line.split(' ').nth(1).unwrap(),
        )
    });
    base.set(url.clone()).unwrap();
    url
}

fn answer(case: Case, requests: &Requests, base: &str, path: &str) -> Reply {
    let file = |name: &str, path: &str| json!({"name": name, "browser_download_url": format!("{base}{path}")});
    match path {
        "/api/releases/latest" => {
            let assets = [
                file(&asset(), "/binary"),
                file("checksums.txt", "/binary-checksums"),
                file("config-checksums.txt", "/config-checksums"),
            ];
            let tag = if case.older { "v2.2.2" } else { "v9.9.9" };
            let release = json!({"tag_name": tag, "assets": assets});
            reply(200, release.to_string())
        }
        "/config-checksums" => {
            requests.config.fetch_add(1, SeqCst);
            match case.failure {
                "config" => reply(503, "fixture config failure"),
                _ => reply(
                    200,
                    format!(
                        "{}  docker-compose.yml\n{}  config/litellm.yaml\n",
                        checksum(COMPOSE),
                        checksum(MODELS)
                    ),
                ),
            }
        }
        path if path.starts_with("/raw/") && path.ends_with("/docker-compose.yml") => {
            reply(200, COMPOSE)
        }
        path if path.starts_with("/raw/") && path.ends_with("/config/litellm.yaml") => {
            reply(200, MODELS)
        }
        "/binary" => {
            requests.binary.fetch_add(1, SeqCst);
            match case.install || ["checksum", "stamp"].contains(&case.failure) {
                true => reply(200, PAYLOAD),
                false => reply(503, "fixture binary failure"),
            }
        }
        "/binary-checksums" => {
            let body = if case.failure == "checksum" {
                "different binary"
            } else {
                PAYLOAD
            };
            reply(200, format!("{}  {}\n", checksum(body), asset()))
        }
        _ => reply(404, ""),
    }
}

struct Outcome {
    output: Output,
    text: String,
    calls: Option<String>,
    requests: Arc<Requests>,
}

fn prepare_home(case: Case, home: &Path, version: &str) {
    let stamp = home.join(".version");
    match case.failure {
        "stamp" => {
            std::fs::create_dir(&stamp).unwrap();
            std::fs::write(stamp.join("kept"), "keep").unwrap();
        }
        _ => std::fs::write(stamp, version).unwrap(),
    }
    std::fs::write(home.join(".env"), SETTINGS).unwrap();
    std::fs::write(home.join("operator-data"), "keep me").unwrap();
}

fn update(case: Case, home: &Path, bin: &Path, launcher: &Path) -> Outcome {
    let version = match case {
        Case { current: true, .. } => "9.9.9",
        Case { older: true, .. } => "3.0.0-rc.1",
        _ => "9.9.8",
    };
    prepare_home(case, home, version);
    let pull = if case.failure == "pull" { "23" } else { "0" };
    write_script(bin, "docker", &DOCKER.replace("PULL", pull));
    let requests = Arc::new(Requests::default());
    let url = release_server(case, &requests);
    let calls = home.join("runtime-calls");
    let mut child = Command::new(launcher);
    child
        .args([
            "--exact",
            "cmd::update::tests::update_process",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", home)
        .env("DECEPTICON_HOME", home)
        .env("PATH", bin)
        .env("DECEPTICON_CONTAINER_RUNTIME", "docker")
        .env("DECEPTICON_LITELLM_USER", "10001:10001")
        .env("DECEPTICON_UPDATE_TEST_URL", url)
        .env("DECEPTICON_TEST_VERSION", version)
        .env("DECEPTICON_UPDATE_TEST_CALLS", &calls)
        .env("NO_COLOR", "1");
    if case.force {
        child.env("DECEPTICON_UPDATE_TEST_FORCE", "1");
    }
    let output = child.output().unwrap();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text += &String::from_utf8_lossy(&output.stderr);
    Outcome {
        output,
        text,
        calls: std::fs::read_to_string(calls).ok(),
        requests,
    }
}

fn check(case: Case) {
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    // The command replaces the program that runs it, so it gets a copy.
    let launcher = bin.path().join("launcher.exe");
    std::fs::hard_link(std::env::current_exe().unwrap(), &launcher)
        .or_else(|_| std::fs::copy(std::env::current_exe().unwrap(), &launcher).map(drop))
        .unwrap();
    let size = launcher.metadata().unwrap().len();
    let outcome = update(case, home.path(), bin.path(), &launcher);
    check_output(case, &outcome);

    let replaced = std::fs::read(&launcher).unwrap() == PAYLOAD.as_bytes();
    assert_eq!(replaced, case.install);
    if !case.install {
        assert_eq!(launcher.metadata().unwrap().len(), size);
        assert!(!bin.path().join("launcher.exe.old").exists());
    }
    let names = std::fs::read_dir(bin.path()).unwrap();
    let mut names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    assert!(!names.any(|name| name.starts_with(".decepticon.")));
    let read = |name: &str| std::fs::read_to_string(home.path().join(name)).unwrap();
    if case.failure != "stamp" {
        let updated = case.install || case.current;
        assert_eq!(read(".version"), if updated { "9.9.9" } else { "9.9.8" });
    }
    assert_eq!(read(".env"), SETTINGS);
    assert_eq!(read("operator-data"), "keep me");
}

fn check_output(case: Case, outcome: &Outcome) {
    let text = &outcome.text;
    let refreshes = case.force || !case.current;
    if !case.error.is_empty() {
        assert_eq!(outcome.output.status.code(), Some(1), "{text}");
        assert!(
            text.contains(case.error) && !text.contains("Update complete"),
            "{text}"
        );
    } else if refreshes {
        assert!(
            outcome.output.status.success() && text.contains("Update complete"),
            "{text}"
        );
    } else {
        assert!(outcome.output.status.success(), "{text}");
        assert!(text.contains("Already up to date (9.9.9)"), "{text}");
        assert_eq!(outcome.requests.config.load(SeqCst), 0);
    }
    if ["config", "pull"].contains(&case.failure) || case.current {
        assert_eq!(outcome.requests.binary.load(SeqCst), 0);
    }
    match &outcome.calls {
        Some(calls) => assert!(refreshes && calls.contains("pull version=9.9.9"), "{calls}"),
        None => assert!(!refreshes || case.failure == "config", "{text}"),
    }
}

fn failing(failure: &'static str, error: &'static str) -> Case {
    Case {
        failure,
        error,
        ..Case::default()
    }
}

#[test]
fn an_upgrade_stops_at_the_first_failure() {
    check(failing("config", "config sync"));
    check(failing("pull", "image pull"));
    check(failing("binary", "binary update"));
    check(failing("checksum", "checksum mismatch"));
    check(Case {
        force: true,
        ..failing("binary", "binary update")
    });
}

#[test]
fn a_forced_refresh_does_not_touch_the_launcher() {
    let refresh = |case| Case {
        force: true,
        current: true,
        ..case
    };
    check(refresh(failing("config", "config sync")));
    check(refresh(failing("pull", "image pull")));
    check(refresh(Case::default()));
}

#[test]
fn the_current_release_needs_no_update() {
    check(Case {
        current: true,
        ..Case::default()
    });
}

#[test]
fn an_upgrade_installs_the_launcher_and_records_the_version() {
    let install = |case| Case {
        install: true,
        ..case
    };
    check(install(Case::default()));
}

#[test]
fn an_upgrade_without_its_version_brings_the_launcher_back() {
    let error = "binary restored after version stamp failure";
    check(failing("stamp", error));
}

#[test]
fn a_forced_refresh_does_not_go_back_to_an_older_release() {
    let case = Case {
        force: true,
        older: true,
        ..Case::default()
    };
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("config")).unwrap();
    let kept = ["docker-compose.yml", "config/litellm.yaml"].map(|name| home.path().join(name));
    for file in &kept {
        std::fs::write(file, "keep previous config").unwrap();
    }
    let launcher = std::env::current_exe().unwrap();
    let outcome = update(case, home.path(), bin.path(), &launcher);
    let text = &outcome.text;
    assert_eq!(outcome.output.status.code(), Some(1), "{text}");
    let refusal = "selected release v2.2.2 is older than installed launcher 3.0.0-rc.1; --force only refreshes the same version";
    assert!(text.contains(refusal), "{text}");
    assert_eq!(outcome.requests.config.load(SeqCst), 0);
    assert_eq!(outcome.requests.binary.load(SeqCst), 0);
    assert_eq!(outcome.calls, None);
    for file in &kept {
        let text = std::fs::read_to_string(file).unwrap();
        assert_eq!(text, "keep previous config");
    }
}
