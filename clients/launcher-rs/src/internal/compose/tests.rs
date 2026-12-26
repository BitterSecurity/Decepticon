mod cli_readiness;
mod live;
mod network;
mod ports;

use std::path::Path;

use super::network_recovery::DiagnosticTail;
use super::query::parse_ps_rows;
use super::*;
use crate::internal::platform::testenv::{TestEnv, write_script};

/// A Compose whose runtime is the given shell script.
fn scripted(home: &Path, name: &str, body: &str) -> Compose {
    let bin = write_script(home, "engine", &format!("#!/bin/sh\n{body}"));
    Compose {
        home: home.to_path_buf(),
        compose_file: home.join("docker-compose.yml"),
        env_file: home.join(".env"),
        runtime: Runtime {
            name: name.to_string(),
            bin: path_arg(&bin),
            ..Runtime::default()
        },
        ..Compose::default()
    }
}

/// A script that writes each of its arguments on a line of `argv`.
fn recorder(home: &Path) -> String {
    format!("printf '%s\\n' \"$@\" > '{}/argv'\n", home.display())
}

fn recorded(home: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(home.join("argv")).unwrap();
    text.lines().map(ToString::to_string).collect()
}

fn plain_env() -> TestEnv {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_STACK_NAME", "")
        .set("DECEPTICON_COMPOSE_PROJECT", "")
        .set("DECEPTICON_WORKSPACE_HOST", "fixture-workspace")
        .unset("DECEPTICON_OPSCONTROL_SOCK_HOST");
    env
}

fn fixed() -> Compose {
    Compose {
        home: "/test".into(),
        compose_file: "/test/docker-compose.yml".into(),
        env_file: "/test/.env".into(),
        ..Compose::default()
    }
}

#[test]
fn new_uses_the_decepticon_home() {
    let mut env = plain_env();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .set("PATH", home.path());
    let compose = Compose::new();
    assert_eq!(compose.home, home.path());
    assert_eq!(compose.compose_file, home.path().join("docker-compose.yml"));
    assert_eq!(compose.env_file, home.path().join(".env"));
    assert_eq!(compose.runtime.bin, "docker");
    assert_eq!(compose.runtime.compose_args, ["compose"]);
}

#[test]
fn all_profiles_covers_every_workload() {
    let want =
        "--profile cli --profile c2-sliver --profile ad --profile reversing --profile openshell";
    assert_eq!(all_profiles().join(" "), want);
}

#[test]
fn base_args_name_the_project() {
    let mut env = plain_env();
    let want = "compose -p decepticon -f /test/docker-compose.yml --env-file /test/.env";
    assert_eq!(fixed().base_args().join(" "), want);
    env.set("DECEPTICON_STACK_NAME", "stack2");
    assert_eq!(fixed().base_args()[2], "decepticon-stack2");
    assert_eq!(container_name("sandbox"), "decepticon-stack2-sandbox");
    env.set("DECEPTICON_STACK_NAME", " ");
    assert_eq!(container_name("sandbox"), "decepticon-sandbox");
}

#[test]
fn image_tag_drops_the_prefix() {
    for (input, want) in [
        ("v1.0.21", "1.0.21"),
        ("1.0.21", "1.0.21"),
        (" latest ", "latest"),
    ] {
        assert_eq!(image_tag(input), want);
    }
}

#[test]
fn overlays_follow_the_user_override() {
    let mut env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let mut compose = scripted(home.path(), "docker", "");
    let user = home.path().join("docker-compose.override.yml");
    let overlay = home.path().join("launcher-overlay.yml");
    let opscontrol = home.path().join("docker-compose.opscontrol.yml");
    compose.overlay_file = Some(overlay.clone());
    assert!(!compose.base_args().contains(&path_arg(&user)));

    std::fs::write(&user, "services: {}\n").unwrap();
    std::fs::write(&opscontrol, "services: {}\n").unwrap();
    assert!(!compose.base_args().contains(&path_arg(&opscontrol)));
    env.set("DECEPTICON_OPSCONTROL_SOCK_HOST", "/run/ops.sock");
    let args = compose.base_args();
    let files: Vec<&String> = args
        .iter()
        .zip(args.iter().skip(1))
        .filter(|(flag, _)| *flag == "-f")
        .map(|(_, file)| file)
        .collect();
    let want = [&compose.compose_file, &user, &overlay, &opscontrol].map(|p| path_arg(p));
    assert_eq!(files, want.iter().collect::<Vec<_>>());
}

#[test]
fn commands_pin_the_installed_version() {
    let mut env = plain_env();
    env.set("DECEPTICON_VERSION", "stale");
    let home = tempfile::tempdir().unwrap();
    let body = format!(
        "printf '%s %s %s' \"$DECEPTICON_VERSION\" \"$COMPOSE_ANSI\" \"$EXTRA\" > '{}/seen'",
        home.path().display()
    );
    let mut compose = scripted(home.path(), "docker", &body);
    compose.extra_env = vec!["EXTRA=1".to_string()];
    let seen = || std::fs::read_to_string(home.path().join("seen")).unwrap();
    std::fs::write(home.path().join(".version"), "v1.2.3\n").unwrap();
    compose.ps().unwrap();
    assert_eq!(seen(), "1.2.3 never 1");
    compose.pull("v2.0.0").unwrap();
    assert_eq!(seen(), "2.0.0  1");
}

#[test]
fn commands_pass_their_arguments() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let compose = scripted(home.path(), "docker", &recorder(home.path()));
    let base = compose.base_args().len();
    let sent = |run: &dyn Fn() -> Result<()>| {
        run().unwrap();
        recorded(home.path())[base..].join(" ")
    };
    let all = all_profiles().join(" ");
    assert_eq!(sent(&|| compose.down()), format!("{all} down"));
    let purge = format!("{all} down --volumes --remove-orphans");
    assert_eq!(sent(&|| compose.down_and_purge()), purge);
    assert_eq!(sent(&|| compose.logs("")), "logs -f");
    assert_eq!(sent(&|| compose.logs("litellm")), "logs -f litellm");
    assert_eq!(
        sent(&|| compose.exec("neo4j", &["ls", "-l"])),
        "exec -T neo4j ls -l"
    );
    assert_eq!(
        sent(&|| compose.run_mcp_stdio()),
        "exec -T -e DECEPTICON_SKIP_BOOT=1 langgraph decepticon-mcp --transport stdio"
    );
}

#[test]
fn run_interactive_forwards_resume_to_the_container() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let compose = scripted(home.path(), "", &recorder(home.path()));
    let thread = Env::from([("DECEPTICON_THREAD_ID".to_string(), "thread-123".to_string())]);
    compose
        .run_interactive(&["cli"], "cli", &thread, &[])
        .unwrap();
    let args = recorded(home.path());
    let base = compose.base_args().len();
    let want = "--profile cli run --rm -e DECEPTICON_THREAD_ID=thread-123 cli";
    assert_eq!(args[base..].join(" "), want);
}

#[test]
fn errors_name_the_command() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let compose = scripted(home.path(), "podman", "echo report; exit 3");
    let failure = |result: Result<()>| {
        let err = result.unwrap_err();
        assert_eq!(err.kind(), go::ErrorKind::Exit(3));
        err.to_string()
    };
    assert_eq!(failure(compose.ps()), "podman compose ps: exit status 3");
    assert_eq!(
        failure(compose.pull("")),
        "podman compose pull: exit status 3"
    );
    let run = compose.run_interactive(&["cli"], "cli", &Env::new(), &["x"]);
    assert_eq!(failure(run), "podman compose run cli: exit status 3");
    let (output, result) = compose.exec_capture(&Context::background(), "cli", &["x"]);
    assert_eq!(output, b"report\n");
    assert_eq!(failure(result), "podman compose exec cli: exit status 3");
}

#[test]
fn cleanup_removes_only_matching_containers() {
    let mut env = plain_env();
    env.set("DECEPTICON_STACK_NAME", "two");
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("log");
    let body = format!(
        "echo \"$*\" >> '{}'\n[ \"$1\" = ps ] && printf 'one\\ntwo\\n'\nexit 0",
        log.display()
    );
    let compose = scripted(home.path(), "docker", &body);
    compose.remove_orphaned_cli();
    compose.clean_scratch();
    let want = "ps -aq --filter name=^decepticon-two-cli\nrm -f one\nrm -f two\n\
                exec decepticon-two-sandbox rm -rf /workspace/.scratch /workspace/.sessions\n";
    assert_eq!(std::fs::read_to_string(log).unwrap(), want);
}

#[test]
fn up_forwards_the_validated_startup_budget() {
    let mut env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let body = format!(
        "{}printf '%s' \"$DECEPTICON_STARTUP_TIMEOUT_SECONDS\" > '{}/budget'",
        recorder(home.path()),
        home.path().display()
    );
    let mut compose = scripted(home.path(), "test", &body);
    let base = compose.base_args().len();
    for input in ["", "1200", "001200", "invalid", "0", "-1"] {
        let want = if input.ends_with("1200") {
            "1200"
        } else {
            "600"
        };
        env.set("DECEPTICON_STARTUP_TIMEOUT_SECONDS", input);
        let up = format!("up -d --no-build --wait --wait-timeout {want}");
        for operation in ["all", "desktop", "databases"] {
            let (result, args) = match operation {
                "all" => (compose.up(&["cli"]), format!("--profile cli {up}")),
                "desktop" => (compose.up_desktop(), format!("{up} langgraph skillogy")),
                _ => (compose.up_databases(), format!("{up} postgres neo4j")),
            };
            result.unwrap();
            assert_eq!(recorded(home.path())[base..].join(" "), args);
            let budget = std::fs::read_to_string(home.path().join("budget")).unwrap();
            assert_eq!(budget, want, "{operation}/{input}");
        }
    }
}

#[test]
fn parse_ps_rows_reads_both_formats() {
    for (name, input, want) in [
        ("empty", "", Some(vec![])),
        ("empty array", "[]", Some(vec![])),
        (
            "array",
            r#" [{"Name" : "a"}, {"Name":"b"}]"#,
            Some(vec![r#"{"Name" : "a"}"#, r#"{"Name":"b"}"#]),
        ),
        (
            "lines",
            "{\"Name\":\"a\"}\r\n\n{\"Name\":\"b\"}\n",
            Some(vec![r#"{"Name":"a"}"#, r#"{"Name":"b"}"#]),
        ),
        ("null", "null", None),
        ("invalid", "{bad}", None),
        ("scalar array", "[1]", None),
        ("open array", "[{}", None),
    ] {
        let rows = parse_ps_rows(input.as_bytes()).ok();
        let want = want.map(|rows| rows.into_iter().map(String::from).collect::<Vec<_>>());
        assert_eq!(rows, want, "{name}");
    }
}

#[test]
fn query_separates_diagnostics_from_output() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let body = "echo 'compose provider notice' >&2\necho '[{\"State\":\"running\"}]'";
    let compose = scripted(home.path(), "podman", body);
    assert_eq!(compose.ps_json().unwrap(), [r#"{"State":"running"}"#]);
    let compose = scripted(home.path(), "podman", "printf ' a\\n\\nb \\n'");
    assert_eq!(compose.service_names().unwrap(), ["a", "b"]);
}

#[test]
fn query_includes_the_error_output() {
    let _env = plain_env();
    let home = tempfile::tempdir().unwrap();
    let compose = scripted(home.path(), "podman", "echo 'compose failed' >&2; exit 1");
    let want = "podman compose ps --format json: exit status 1: compose failed";
    assert_eq!(compose.ps_json().unwrap_err().to_string(), want);
}

#[test]
fn diagnostic_tail_keeps_only_the_bounded_end() {
    use std::io::Write;
    for chunks in [&["0123456789"][..], &["012", "345", "6789"]] {
        let mut tail = DiagnosticTail {
            limit: 5,
            ..DiagnosticTail::default()
        };
        for chunk in chunks {
            assert_eq!(tail.write(chunk.as_bytes()).unwrap(), chunk.len());
        }
        assert_eq!(tail.bytes, b"56789");
        assert!(tail.truncated);
    }
}
