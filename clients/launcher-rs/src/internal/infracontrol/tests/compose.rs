use std::path::Path;

use regex::Regex;

use super::super::labels::labeled_compose_override;
use super::super::{Backend as _, DockerComposeBackend, user_compose_override_file};
use super::{golden, golden_path};
use crate::internal::platform::go::Context;
use crate::internal::platform::testenv::{TestEnv, write_script};
use crate::internal::runtime::Runtime;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&arg| arg.to_owned()).collect()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn run(command: crate::internal::platform::go::Command) -> String {
    let output = command.output(&Context::background());
    output.result.unwrap();
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn podman_uses_its_binary_and_the_compose_prefix() {
    let mut env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", dir.path());
    let bin = write_script(dir.path(), "podman", "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
    let runtime = Runtime {
        name: "podman".to_owned(),
        bin: text(&bin),
        compose_args: strings(&["compose"]),
        ..Runtime::default()
    };
    let home = dir.path();
    let backend =
        DockerComposeBackend::with_files(home.join("compose.yml"), home.join(".env"), runtime);
    let mut args = backend.base_args();
    args.extend(strings(&["config", "--services"]));
    let out = run(backend.command(&args).unwrap());
    assert!(
        out.starts_with("compose -p ") && out.contains(" config --services"),
        "{out}"
    );
}

#[test]
fn the_podman_compose_wrapper_only_runs_compose() {
    let mut env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", dir.path());
    let script = |name: &str, label: &str| {
        let body = format!("#!/bin/sh\nprintf '{label} %s\\n' \"$*\"\n");
        text(&write_script(dir.path(), name, &body))
    };
    let runtime = Runtime {
        name: "podman".to_owned(),
        bin: script("podman-compose", "compose"),
        engine_bin: script("podman", "engine"),
        ..Runtime::default()
    };
    let backend = DockerComposeBackend::with_files("c.yml".into(), ".env".into(), runtime);
    for verb in ["ps", "stop", "rm", "inspect"] {
        let out = run(backend.engine_command(&strings(&[verb])).unwrap());
        assert_eq!(out, format!("engine {verb}\n"));
    }
    let out = run(backend.command(&strings(&["version"])).unwrap());
    assert_eq!(out, "compose version\n");
}

#[test]
fn the_user_override_merges_between_the_base_file_and_the_daemon_overlay() {
    let _env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let extra = home.join("docker-compose.opscontrol.yml");
    let user = home.join("docker-compose.override.yml");
    let mut backend = DockerComposeBackend::with_files(
        home.join("docker-compose.yml"),
        home.join(".env"),
        Runtime::default(),
    );
    backend.extra_files = vec![extra.clone()];
    let files = |backend: &DockerComposeBackend| -> Vec<String> {
        let args = backend.base_args();
        args.windows(2)
            .filter(|pair| pair[0] == "-f")
            .map(|pair| pair[1].clone())
            .collect()
    };
    let base = text(&backend.compose_file);
    assert_eq!(files(&backend), [base.clone(), text(&extra)]);
    std::fs::write(&user, "services: {}\n").unwrap();
    assert_eq!(files(&backend), [base, text(&user), text(&extra)]);
}

#[test]
fn anything_at_the_override_path_reaches_compose() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("docker-compose.yml");
    let user = dir.path().join("docker-compose.override.yml");
    for omitted in [Path::new(""), &user, &user.join("."), &base] {
        assert_eq!(
            user_compose_override_file(omitted),
            None,
            "{}",
            omitted.display()
        );
    }
    // A dangling link, broken YAML or a directory must fail loudly in compose,
    // not silently drop the user's settings.
    std::os::unix::fs::symlink(dir.path().join("missing.yml"), &user).unwrap();
    assert_eq!(user_compose_override_file(&base).as_ref(), Some(&user));
    std::fs::remove_file(&user).unwrap();
    for content in ["services: {}\n", "services: [unclosed\n"] {
        std::fs::write(&user, content).unwrap();
        assert_eq!(user_compose_override_file(&base).as_ref(), Some(&user));
    }
    std::fs::remove_file(&user).unwrap();
    std::fs::create_dir(&user).unwrap();
    assert_eq!(user_compose_override_file(&base).as_ref(), Some(&user));
}

#[test]
fn every_service_of_a_workload_is_labelled() {
    let services = strings(&["bhce", "bhce-neo4j"]);
    let file = labeled_compose_override(&services, "ad", "eng-1", "run-1").unwrap();
    let path = file.to_path_buf();
    let body = std::fs::read_to_string(&path).unwrap();
    let document: serde_json::Value = serde_json::from_str(&body).unwrap();
    for service in services {
        let labels = &document["services"][&service]["labels"];
        assert_eq!(labels["decepticon.engagement"], "eng-1");
        assert_eq!(labels["decepticon.run"], "run-1");
        assert_eq!(labels["decepticon.workload"], "ad");
    }
    drop(file);
    assert!(!path.exists(), "the override outlived its handle");
}

fn compose_home(env: &mut TestEnv, home: &Path) -> DockerComposeBackend {
    env.set("DECEPTICON_HOME", home)
        .set("DECEPTICON_STACK_NAME", "stack2")
        .set("COMPOSE_PROFILES", "leak")
        .set("FAKE_LOG", home.join("calls.log"));
    for name in [
        "DECEPTICON_OPSCONTROL_RUN_DIR",
        "DECEPTICON_LITELLM_USER",
        "DECEPTICON_STARTUP_TIMEOUT_SECONDS",
        "DECEPTICON_COMPOSE_PROJECT",
    ] {
        env.set(name, "");
    }
    let settings =
        "DECEPTICON_LITELLM_USER=1234:2345\nBHCE_DEFAULT_ADMIN_PASSWORD=configured-secret\n";
    std::fs::write(home.join(".env"), settings).unwrap();
    std::fs::write(home.join("docker-compose.override.yml"), "services: {}\n").unwrap();
    std::fs::create_dir_all(home.join("workspace/eng-1")).unwrap();
    let fake = std::fs::read_to_string(golden_path("fake-docker.sh")).unwrap();
    let bin = text(&write_script(home, "docker", &fake));
    let runtime = Runtime {
        name: "docker".to_owned(),
        bin: bin.clone(),
        engine_bin: bin,
        compose_args: strings(&["compose"]),
        ..Runtime::default()
    };
    let mut backend = DockerComposeBackend::with_files(
        home.join("docker-compose.yml"),
        home.join(".env"),
        runtime,
    );
    backend.extra_files = vec![home.join("docker-compose.opscontrol.yml")];
    backend
}

/// Every engine command line, its input, its environment and every error of a
/// start and a stop, against a recording of the Go backend.
#[test]
fn starts_and_stops_run_the_commands_the_go_backend_runs() {
    let mut env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let backend = compose_home(&mut env, &home);
    let ctx = Context::background();
    let mut out = String::new();
    for (workload, engagement) in [
        ("c2-sliver", ""),
        ("c2-sliver", "eng-1"),
        ("reversing", "eng-1"),
        ("reversing", "eng-2"),
        ("ad", "eng-1"),
        ("mobile", "eng-1"),
        ("cloud", "eng-1"),
        ("phishing", "eng-1"),
    ] {
        let mut say = |what: String, error: Option<String>| {
            let error = error.unwrap_or_else(|| "<nil>".to_owned());
            out.push_str(&format!("== {what}: {error}\n"));
        };
        let started = backend.start(&ctx, workload, engagement);
        say(
            format!("start {workload} {engagement}"),
            started.err().map(|error| error.to_string()),
        );
        let stopped = backend.stop(&ctx, workload);
        say(
            format!("stop {workload}"),
            stopped.err().map(|error| error.to_string()),
        );
        let log = home.join("calls.log");
        if log.exists() {
            out.push_str(&std::fs::read_to_string(&log).unwrap());
            std::fs::remove_file(&log).unwrap();
        }
    }
    let labels = Regex::new(r"\S*/decepticon-ops-labels-\w+\.json").unwrap();
    let run = Regex::new(r#"decepticon\.run([=":]+)[0-9a-f]{24}"#).unwrap();
    let out = out.replace(&text(&home), "$HOME");
    let out = labels.replace_all(&out, "$$LABELS");
    let out = run.replace_all(&out, "decepticon.run${1}$$RUN");
    assert_eq!(out, golden("compose.txt"));
}
