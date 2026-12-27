//! Replays the calls recorded from the Python files below `config/`.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::prepare::{check_credentials, open_traverse, prepare_home, runtime_user};
use super::requested::requested_models;
use super::routes::model_entry;
use super::start::{is_wsl, replace_config};
use super::{Env, Paths, config, egress, ollama};
use crate::loopback::{Reply, Seen, closed_address, serve};
use crate::python_object::error_line;
use crate::python_tool::parity::read_fixture;

const RECORDED: &str = include_str!("../../fixtures/parity-units/litellm.json");
/// Loopback, but not one of the names that the probe refuses.
const HOST: &str = "127.0.0.2";

fn strings(value: &Value) -> Env {
    let map = value.as_object().unwrap().iter();
    map.map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
        .collect()
}

fn run_config(case: &Value, recorded: &Value, root: &Path) -> Value {
    let shown = root.to_str().unwrap();
    let paths = Paths {
        root_home: root.join("root"),
        config: root.join(case["default"].as_str().unwrap_or("absent.yaml")),
        catalog: root.join("catalog.json"),
        generated: root.join("private/config.yaml"),
        kernel_version: root.join("version"),
    };
    fs::write(&paths.catalog, recorded["catalog"].to_string()).unwrap();
    if let Some(base) = case["base"].as_str() {
        let text = recorded["bases"][base].as_str().unwrap_or(base);
        fs::write(root.join("base.yaml"), text).unwrap();
    }
    let mut args: Vec<String> = case["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().replace("<dir>", shown))
        .collect();
    match replace_config(&mut args, &paths, &strings(&case["env"])) {
        Ok(line) => {
            if let Ok(info) = fs::metadata(&paths.generated) {
                assert_eq!(info.mode() & 0o777, 0o600);
                let directory = fs::metadata(root.join("private")).unwrap();
                assert_eq!(directory.mode() & 0o777, 0o700);
            }
            let args: Vec<_> = args.iter().map(|arg| arg.replace(shown, "<dir>")).collect();
            json!({
                "args": args,
                "stdout": line + "\n",
                "config": fs::read_to_string(&paths.generated).ok(),
            })
        }
        Err(stop) => {
            let error = stop.0.replace(shown, "<dir>");
            let cut = "is not valid YAML: ";
            let error = match error.split_once(cut) {
                Some((start, _)) => format!("{start}{cut}"),
                None => error,
            };
            json!({"error": error})
        }
    }
}

#[test]
fn configurations_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    for case in recorded["configs"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        let actual = run_config(case, &recorded, root.path());
        let expected = &case["expected"];
        for name in ["error", "args", "stdout", "config"] {
            let what = format!("{name} of {} {}", case["base"], case["env"]);
            match (actual[name].as_str(), expected[name].as_str()) {
                (Some(actual), Some(expected)) if actual != expected => {
                    let mut lines = actual.lines().zip(expected.lines());
                    let different = lines.find(|(actual, expected)| actual != expected);
                    panic!("{what}: {different:?}");
                }
                _ => assert_eq!(actual[name], expected[name], "{what}"),
            }
        }
    }
}

#[test]
fn model_entries_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    for case in recorded["entries"].as_array().unwrap() {
        let model = case["model"].as_str().unwrap();
        let actual = match model_entry(model, &strings(&case["env"])) {
            Ok(entry) => entry.to_json(),
            Err(error) => error_line(&error).into(),
        };
        // As text, because the order of the fields counts.
        let expected = case["expected"].to_string();
        assert_eq!(actual.to_string(), expected, "{model} {}", case["env"]);
    }
}

#[test]
fn the_generated_file_is_never_written_through_a_link() {
    let root = tempfile::tempdir().unwrap();
    let victim = root.path().join("victim");
    fs::write(&victim, "kept").unwrap();
    let link = root.path().join("config.yaml");
    std::os::unix::fs::symlink(&victim, &link).unwrap();
    assert!(config::write_private(&link, "changed").is_err());
    assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");
}

fn recorded_reply(reply: &Value) -> Option<Reply> {
    if reply == "wait" {
        let delay = Duration::from_secs(4);
        return Some(Reply {
            delay,
            ..Reply::default()
        });
    }
    let reply = reply.as_array()?;
    Some(Reply {
        status: u16::try_from(reply[0].as_u64()?).ok()?,
        reason: reply[1].as_str()?.into(),
        headers: strings(&reply[2]).into_iter().collect(),
        body: reply[3].as_str()?.into(),
        delay: Duration::ZERO,
    })
}

fn shown_request(seen: &Seen) -> Value {
    let headers = ["Authorization", "Content-Type"].map(|name| seen.header(name));
    json!([seen.method, seen.path, headers, seen.body])
}

async fn run_probe(case: &Value) -> Value {
    let replies = case["replies"].clone();
    let (server, log) = serve(HOST, move |seen| recorded_reply(&replies[&seen.path])).await;
    let hosts = [
        ("<server>", server.to_string()),
        ("<closed>", closed_address(HOST).await.to_string()),
    ];
    let mut env = strings(&case["env"]);
    for value in env.values_mut() {
        for (name, host) in &hosts {
            *value = value.replace(name, host);
        }
    }
    let mut printed = String::new();
    let requested = requested_models(&env);
    ollama::check(&requested, &env, case["wsl"] == true, |line| {
        printed.push_str(&line);
        printed.push('\n');
    })
    .await;
    for (name, host) in &hosts {
        printed = printed.replace(host, name);
    }
    let log: Vec<_> = log.lock().unwrap().iter().map(shown_request).collect();
    json!({"stdout": printed, "log": log})
}

#[tokio::test]
async fn ollama_probes_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    let cases = recorded["probes"].as_array().unwrap();
    let runs = cases.iter().map(run_probe);
    let results = futures::future::join_all(runs).await;
    for (case, actual) in cases.iter().zip(results) {
        assert_eq!(
            actual, case["expected"],
            "{} {}",
            case["env"], case["replies"]
        );
    }
}

#[tokio::test]
async fn an_unreachable_host_is_a_warning() {
    let recorded = read_fixture(RECORDED);
    let (open, _) = serve(HOST, |_| None).await;
    let closed = closed_address(HOST).await;
    let ip = open.ip().to_string();
    let hosts = [(ip.as_str(), open.port()), (ip.as_str(), closed.port())];
    let warnings = egress::warnings(&hosts, Duration::from_secs(5)).concat();
    let warnings = warnings.replace(&closed.port().to_string(), "<closed>");
    assert_eq!(Value::from(warnings), recorded["egress"]);
}

#[test]
fn runtime_users_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    for (text, expected) in recorded["users"].as_object().unwrap() {
        let actual = match runtime_user(text) {
            Ok(user) => json!(user),
            Err(message) => message.into(),
        };
        assert_eq!(&actual, expected, "{text:?}");
    }
}

fn run_home(case: &Value, root: &Path) -> Value {
    let shown = root.to_str().unwrap();
    for (name, mode) in case["directories"].as_object().unwrap() {
        let path = root.join(name);
        fs::create_dir(&path).unwrap();
        let mode = u32::try_from(mode.as_u64().unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    for (name, text) in strings(&case["files"]) {
        fs::write(root.join(name), text).unwrap();
    }
    for (name, target) in strings(&case["links"]) {
        std::os::unix::fs::symlink(root.join(target), root.join(name)).unwrap();
    }
    let mut env = strings(&case["env"]);
    for value in env.values_mut() {
        *value = value.replace("<dir>", shown);
    }
    let uid = fs::metadata(root).unwrap().uid();
    let home = prepare_home(&env, uid);
    match home.and_then(|home| check_credentials(&env).map(|()| home)) {
        Ok(home) => {
            let mode = fs::metadata(&home).unwrap().mode() & 0o777;
            let home = home.to_str().unwrap().replace(shown, "<dir>");
            json!({"home": home, "mode": format!("{mode:o}")})
        }
        Err(error) => json!({"error": error}),
    }
}

#[test]
fn homes_and_credentials_match_the_recorded_ones() {
    let recorded = read_fixture(RECORDED);
    for case in recorded["homes"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(run_home(case, root.path()), case["expected"], "{case}");
    }
}

#[test]
fn only_a_closed_home_of_root_is_opened() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let other = (4_000_000, 4_000_000);
    assert!(open_traverse(&home, other).is_ok());
    fs::create_dir(&home).unwrap();
    for (before, after) in [(0o700, 0o711), (0o755, 0o755), (0o701, 0o701)] {
        fs::set_permissions(&home, fs::Permissions::from_mode(before)).unwrap();
        open_traverse(&home, other).unwrap();
        assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, after);
    }
}

#[test]
fn wsl_is_known_by_its_variables_or_its_kernel() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths {
        kernel_version: root.path().join("version"),
        ..Paths::default()
    };
    let env = |name: &str| Env::from([(name.to_owned(), "x".to_owned())]);
    assert!(!is_wsl(&env("OTHER"), &paths));
    assert!(is_wsl(&env("WSL_DISTRO_NAME"), &paths));
    assert!(is_wsl(&env("WSL_INTEROP"), &paths));
    let kernels = HashMap::from([("Linux 6.1-Microsoft-x", true), ("Linux 6.1", false)]);
    for (version, expected) in kernels {
        fs::write(&paths.kernel_version, version).unwrap();
        assert_eq!(is_wsl(&Env::new(), &paths), expected, "{version}");
    }
}
