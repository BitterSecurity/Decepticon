use std::collections::BTreeMap;

use serde::Deserialize;

use super::service::CONTAINER_FORMAT;
use super::*;
use crate::internal::platform::testenv::TestEnv;

const PRIVATE: &str = "private-host.example/secret-path?token=secret";

#[derive(Deserialize)]
struct Golden {
    reports: BTreeMap<String, String>,
    versions: BTreeMap<String, String>,
}

fn golden() -> Golden {
    let text = include_str!("../../../tests/golden/cmd/doctor_share.json");
    serde_json::from_str(text).unwrap()
}

/// Checks with private text in every field that has free text.
fn detailed_report() -> DoctorReport {
    let mut report = DoctorReport::default();
    report.require("langgraph", false, PRIVATE, PRIVATE);
    report.note(PRIVATE, true, PRIVATE, "");
    report.note("blue_sensor", false, PRIVATE, "");
    report.require("auth", true, PRIVATE, "");
    report
}

fn home() -> (TestEnv, tempfile::TempDir) {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_STACK_NAME", "share-fixture")
        .set("DECEPTICON_COMPOSE_PROJECT", "support-fixture");
    std::fs::write(home.path().join("docker-compose.yml"), "synthetic").unwrap();
    (env, home)
}

#[test]
fn versions_match_go() {
    for (value, shown) in golden().versions {
        assert_eq!(share_version(&value), shown, "{value:?}");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn reports_match_go() {
    use crate::internal::platform::gojson::marshal;
    let (_env, _home) = home();
    let engine = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/cmd/fake-engine.sh"
    );
    let runtime = |name: &str, version: &str| Runtime {
        name: name.to_owned(),
        engine_bin: engine.to_owned(),
        version: version.to_owned(),
        ..Runtime::default()
    };
    let golden = golden().reports;
    for (name, runtime) in [
        ("docker", Some(runtime("docker", "28.1.0"))),
        ("podman", Some(runtime("podman", PRIVATE))),
        ("none", None),
        ("other", Some(runtime("private-engine", "28.1.0"))),
    ] {
        let ctx = Context::background();
        let share = collect(&ctx, &detailed_report(), runtime.as_ref(), "v2.2.1");
        let (text, json) = (share.to_string(), marshal(&share).unwrap() + "\n");
        assert_eq!(text, golden[&format!("{name} text")]);
        assert_eq!(json, golden[&format!("{name} json")]);
        for output in [text, json] {
            assert!(!output.contains("private") && !output.contains("token="));
        }
    }
}

#[test]
fn the_engine_reports_mounts_only_as_present_or_missing() {
    let (before, mounts) = CONTAINER_FORMAT.split_once("{{range .Mounts}}").unwrap();
    assert!(!before.contains("Mounts") && !mounts.contains(".Source"));
    assert!(!CONTAINER_FORMAT.contains(".Env"));
}

#[test]
fn fingerprints_describe_regular_files_only() {
    let (_env, home) = home();
    let status = |name| fingerprint_config(name).status;
    let observed = fingerprint_config("docker-compose.yml");
    assert_eq!((observed.status, observed.sha256.len()), ("observed", 64));
    let path = home.path().join("docker-compose.yml");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(4 << 20)
        .unwrap();
    assert_eq!(status("docker-compose.yml"), "observed");
    std::fs::File::create(&path)
        .unwrap()
        .set_len((4 << 20) + 1)
        .unwrap();
    assert_eq!(status("docker-compose.yml"), "too_large");
    assert_eq!(status("config/litellm.yaml"), "missing");
    std::fs::create_dir_all(home.path().join("config/litellm.yaml")).unwrap();
    assert_eq!(status("config/litellm.yaml"), "unavailable");
    #[cfg(unix)]
    {
        let link = home.path().join("link");
        std::fs::write(&path, "small").unwrap();
        std::os::unix::fs::symlink(&path, link).unwrap();
        assert_eq!(status("link"), "unavailable");
    }
}

#[cfg(unix)]
#[test]
fn a_wrong_or_endless_answer_is_unknown() {
    use super::service::inspect_service;
    use crate::internal::platform::testenv::write_script;
    let (_env, home) = home();
    let service = |script: &str| {
        let engine = write_script(home.path(), "engine", script);
        let runtime = Runtime {
            name: "docker".to_owned(),
            engine_bin: engine.to_str().unwrap().to_owned(),
            ..Runtime::default()
        };
        inspect_service(&Context::background(), &runtime, "langgraph", "2.2.2")
    };
    let running = r#"{"project":"support-fixture","state":{"Status":"running"}}"#;
    let answer = |padding: usize, code: u8| {
        format!("#!/bin/sh\nprintf '%s%{padding}s' '{running}' ''\nexit {code}\n")
    };
    let limit = 32 * 1024 - running.len();
    for (script, state) in [
        (answer(0, 0), "running"),
        (answer(limit, 0), "running"),
        (answer(limit + 1, 0), "unknown"),
        (answer(0, 1), "unknown"),
        ("#!/bin/sh\necho '{'\n".to_owned(), "unknown"),
    ] {
        assert_eq!(service(&script).state, state, "{script}");
    }
}
