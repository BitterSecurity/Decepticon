use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use super::stix_bootstrap::{Release, STIX_SHA256, STIX_URL, ensure_stix_bundle};
use super::*;
use crate::python_call::recorded;

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn cases(text: &str) -> Vec<Value> {
    let fixture: Value = serde_json::from_str(text).unwrap();
    fixture["cases"].as_array().unwrap().clone()
}

/// Drops the statements that every dump has, as the recorder does.
fn without_seeds(dump: &str) -> String {
    let mut graph = Graph::default();
    seeds::emit_all(&mut graph).unwrap();
    let seeded = emit::cypher(&graph);
    let seeded: BTreeSet<_> = seeded.split(";\n").skip(1).collect();
    let kept = dump.split(";\n").filter(|part| !seeded.contains(part));
    kept.collect::<Vec<_>>().join(";\n")
}

#[test]
fn command_line_matches_recorded_python_runs() {
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_builder.json"
    )) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let shown = root.to_str().unwrap();
        recorded::write_files(root, &case["files"]);
        let argv = case["argv"].as_array().unwrap().iter();
        let argv = argv.map(|item| item.as_str().unwrap().replace("<workspace>", shown));
        let expected = &case["expected"];
        let actual = match cli::run(argv) {
            Ok(exit) if expected.get("stdout").is_none() => json!({"exit": exit.code}),
            Ok(exit) => json!({
                "exit": exit.code,
                "stdout": exit.stdout.replace(shown, "<workspace>"),
                "stderr": exit.stderr.replace(shown, "<workspace>"),
                "cypher": std::fs::read_to_string(root.join("out.cypher")).ok().map(|dump| without_seeds(&dump)),
            }),
            Err(Fail::Py("JSONDecodeError", _)) => json!({"raises": "JSONDecodeError"}),
            Err(Fail::Py(kind, message)) => {
                json!({"raises": kind, "message": message.replace(shown, "<workspace>")})
            }
            Err(other) => panic!("{other:?}"),
        };
        assert_eq!(&actual, expected, "{}", case["name"]);
    }
}

#[test]
fn seed_checks_match_recorded_python_results() {
    let phases = seeds::load_phases(seeds::PHASES).unwrap();
    for case in cases(include_str!(
        "../../../fixtures/parity-units/skillogy_seeds.json"
    )) {
        let source = ("seed", case["yaml"].as_str().unwrap());
        let names = match case["file"].as_str().unwrap() {
            "phases" => seeds::load_phases(source).map(|found| found.len()),
            "asset_types" => seeds::load_asset_types(source, &phases).map(|found| found.len()),
            _ => seeds::load_mocs(source, &phases).map(|found| found.len()),
        };
        let expected = &case["expected"];
        match names {
            Ok(count) => assert_eq!(expected["names"].as_array().unwrap().len(), count),
            Err(Fail::Py(kind, message)) => {
                let actual = json!({"raises": kind, "message": message});
                assert_eq!(&actual, expected, "{}", case["name"]);
            }
            Err(other) => panic!("{other:?}"),
        }
    }
}

#[test]
fn seed_files_are_the_python_package_files() {
    let seeds_dir = Path::new(REPO).join("packages/decepticon/decepticon/skillogy/builder/seeds");
    for (name, text) in [seeds::PHASES, seeds::ASSET_TYPES, seeds::MOCS] {
        let python = std::fs::read_to_string(seeds_dir.join(name)).unwrap();
        assert_eq!(text, python, "{name}");
    }
}

/// The statements of a dump that do not need the MITRE bundle.
fn statements_without_mitre(dump: &str) -> BTreeSet<&str> {
    const MITRE: [&str; 5] = [
        "MERGE (n:Tactic ",
        "MERGE (n:Technique ",
        "MERGE (n:MatrixVersion ",
        "MATCH (a:Tactic ",
        "MATCH (a:Technique ",
    ];
    dump.split(";\n")
        .map(|statement| statement.trim_start_matches("// === nodes ===\n"))
        .map(|statement| statement.trim_start_matches("\n// === edges ===\n"))
        .filter(|statement| !MITRE.iter().any(|prefix| statement.starts_with(prefix)))
        .skip(1)
        .collect()
}

/// The committed dump comes from the Python builder over the same skills.
#[test]
fn shipped_skills_give_the_committed_dump() {
    let skills = Path::new(REPO).join("packages/decepticon/decepticon/skills");
    let committed = std::fs::read_to_string(skills.join(".graph/skills.cypher")).unwrap();
    let graph = build_graph(&skills, None, "", "1970-01-01T00:00:00+00:00").unwrap();
    let built = emit::cypher(&graph);
    let (built, committed) = (
        statements_without_mitre(&built),
        statements_without_mitre(&committed),
    );
    assert!(built.len() > 5000, "{}", built.len());
    for statement in &built {
        assert!(committed.contains(statement), "not committed: {statement}");
    }
    for statement in &committed {
        assert!(built.contains(statement), "not built: {statement}");
    }
}

#[test]
fn a_plain_build_stamps_the_time() {
    let directory = tempfile::tempdir().unwrap();
    let out = directory.path().join("out.cypher");
    let skills = directory.path().join("skills/a");
    std::fs::create_dir_all(&skills).unwrap();
    std::fs::write(
        skills.join("SKILL.md"),
        "---\nname: a\ndescription: d\n---\n",
    )
    .unwrap();
    let argv = [
        "--no-mitre".to_owned(),
        format!("--skills-root={}", directory.path().display()),
        format!("--out={}", out.display()),
    ];
    assert_eq!(cli::run(argv.into_iter()).unwrap().code, 0);
    let dump = std::fs::read_to_string(out).unwrap();
    let stamp = regex::Regex::new(
        r"n\.built_at = '20\d\d-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{6})?\+00:00', n\.commit_sha = '([0-9a-f]{40})?'",
    )
    .unwrap();
    let line = dump
        .lines()
        .find(|line| line.contains("n.commit_sha"))
        .unwrap();
    let line = line.replace("n.content_sha256", "\n");
    let line = line.split_once("n.body = '', ").unwrap().1;
    assert!(stamp.is_match(line), "{line}");
}

/// Serves `replies` in turn and counts the requests.
async fn serve(replies: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<usize>>) {
    let count = Arc::new(Mutex::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/stix", listener.local_addr().unwrap());
    let seen = count.clone();
    let app = Router::new().fallback(move || {
        let mut seen = seen.lock().unwrap();
        let (status, body) = replies[(*seen).min(replies.len() - 1)];
        *seen += 1;
        async move { (StatusCode::from_u16(status).unwrap(), body) }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, count)
}

const PAYLOAD: &str = "{\"type\":\"bundle\"}";
const NO_WAIT: [Duration; 3] = [Duration::ZERO; 3];

/// Runs one download and gives its result, the request count and the files left.
async fn fetch(replies: Vec<(u16, &'static str)>, sha256: &str) -> (Value, usize, Vec<String>) {
    let (url, count) = serve(replies).await;
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("cache/enterprise.json");
    let release = Release {
        url: &url,
        sha256,
        retry_delays: &NO_WAIT,
    };
    let result = match ensure_stix_bundle(Some(&output), &release).await {
        Ok(path) => json!(std::fs::read_to_string(path).unwrap()),
        Err(Fail::Py(kind, _)) => json!({"raises": kind}),
        Err(other) => panic!("{other:?}"),
    };
    let files = std::fs::read_dir(directory.path().join("cache")).unwrap();
    let files = files.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let count = *count.lock().unwrap();
    (result, count, files.collect())
}

/// The same cases as `test_stix_bootstrap.py`, over loopback HTTP.
#[tokio::test]
async fn bundle_download_retries_only_transient_failures_and_checks_the_hash() {
    let sha256 = format!("{:x}", Sha256::digest(PAYLOAD));
    let installed = vec!["enterprise.json".to_owned()];
    let ok = (200, PAYLOAD);
    assert_eq!(
        fetch(vec![(503, ""), ok], &sha256).await,
        (json!(PAYLOAD), 2, installed)
    );
    let http_error = json!({"raises": "HTTPError"});
    assert_eq!(
        fetch(vec![(404, ""), ok], &sha256).await,
        (http_error.clone(), 1, vec![])
    );
    assert_eq!(
        fetch(vec![(503, "")], &sha256).await,
        (http_error, 4, vec![])
    );
    assert_eq!(
        fetch(vec![ok], &"0".repeat(64)).await,
        (json!({"raises": "ValueError"}), 1, vec![])
    );
}

#[tokio::test]
async fn an_existing_bundle_is_checked_and_never_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("enterprise.json");
    std::fs::write(&output, PAYLOAD).unwrap();
    let sha256 = format!("{:x}", Sha256::digest(PAYLOAD));
    let release = |sha256| Release {
        url: "http://127.0.0.1:9/unused",
        sha256,
        retry_delays: &NO_WAIT,
    };
    let found = ensure_stix_bundle(Some(&output), &release(&sha256)).await;
    assert_eq!(found.unwrap(), output);
    let wrong = ensure_stix_bundle(Some(&output), &release("00")).await;
    assert!(matches!(wrong, Err(Fail::Py("ValueError", _))));
    assert_eq!(std::fs::read_to_string(&output).unwrap(), PAYLOAD);
}

#[test]
fn the_pinned_release_is_the_python_one() {
    let python =
        Path::new(REPO).join("packages/decepticon/decepticon/skillogy/builder/stix_bootstrap.py");
    let python = std::fs::read_to_string(python).unwrap();
    let python = python.replace("\"\n    \"", "");
    assert!(python.contains(&format!("\"{STIX_URL}\"")));
    assert!(python.contains(STIX_SHA256));
}
