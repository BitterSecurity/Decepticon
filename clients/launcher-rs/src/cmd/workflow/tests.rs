use super::workflow_environment;
use crate::cobra::{Command, Flag, Invocation};
use crate::internal::config::Env;
use crate::internal::platform::go::Result;
use crate::internal::platform::testenv::TestEnv;

const KEYS: [&str; 4] = [
    "DECEPTICON_WORKFLOW_ID",
    "DECEPTICON_WORKFLOW_VERSION",
    "DECEPTICON_PLANNING_WORKFLOW_ID",
    "DECEPTICON_PLANNING_WORKFLOW_VERSION",
];

/// The selection for a `.env`, process variables and flags.
fn select(file: &str, process: &[&str], flags: &[&str]) -> Result<Env> {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    for key in KEYS {
        env.unset(key);
    }
    for (key, value) in KEYS.iter().zip(process) {
        env.set(key, value);
    }
    if !file.is_empty() {
        std::fs::write(home.path().join(".env"), file).unwrap();
    }
    let root = Command::new("decepticon")
        .flag(Flag::string("workflow", "", ""))
        .flag(Flag::string("workflow-version", "", ""));
    workflow_environment(&Invocation::of(&root, flags))
}

/// Expected values in the order of [`KEYS`]; an empty one is not selected.
fn assert_selected(selected: Result<Env>, values: [&str; 4]) {
    let pairs = KEYS
        .iter()
        .zip(values)
        .filter(|(_, value)| !value.is_empty());
    let expected: Env = pairs
        .map(|(k, v)| ((*k).to_owned(), v.to_owned()))
        .collect();
    assert_eq!(selected, Ok(expected));
}

#[test]
fn a_flag_wins_over_the_process_and_the_file() {
    let both = "DECEPTICON_WORKFLOW_ID=pentest\nDECEPTICON_WORKFLOW_VERSION=1\n";
    let all = format!(
        "{both}DECEPTICON_PLANNING_WORKFLOW_ID=planning\nDECEPTICON_PLANNING_WORKFLOW_VERSION=1\n"
    );
    assert_selected(select("", &[], &[]), ["", "", "", ""]);
    assert_selected(select(&all, &[], &[]), ["pentest", "1", "planning", "1"]);
    let flags = [
        "--workflow",
        "custom_process",
        "--workflow-version",
        "v2.1+build-3",
    ];
    let selected = select(both, &[], &flags);
    assert_selected(selected, ["custom_process", "v2.1+build-3", "", ""]);
    let selected = select("DECEPTICON_WORKFLOW_ID=pentest\n", &[], &flags[2..]);
    assert_selected(selected, ["pentest", "v2.1+build-3", "", ""]);

    let process = ["process_workflow", "2", "process_planning", "3"];
    assert_selected(select(&all, &process, &[]), process);
    let flags = ["--workflow", "flag_workflow", "--workflow-version", "4"];
    let expected = ["flag_workflow", "4", "process_planning", "3"];
    assert_selected(select(&all, &process, &flags), expected);
    // Even an empty variable hides the file.
    assert_selected(select(both, &["", ""], &[]), ["", "", "", ""]);
}

#[test]
fn an_invalid_selection_is_refused() {
    let invalid_id = "invalid DECEPTICON_WORKFLOW_ID: use 1-128 lowercase letters, digits, underscores or hyphens, starting with a letter";
    let invalid_version = "invalid DECEPTICON_WORKFLOW_VERSION: use 1-128 letters, digits, dots, underscores, plus signs or hyphens, starting with a letter or digit";
    let without_id = "DECEPTICON_WORKFLOW_VERSION requires DECEPTICON_WORKFLOW_ID";
    let long_id = "a".repeat(129);
    let long_version = "1".repeat(129);
    let version = |version| ["--workflow", "pentest", "--workflow-version", version];
    for (file, flags, expected) in [
        ("", &["--workflow-version", "1"][..], without_id),
        ("", &["--workflow="], "--workflow must not be empty"),
        ("", &["--workflow", "../pentest"], invalid_id),
        ("", &["--workflow", "Pentest"], invalid_id),
        ("", &["--workflow", &long_id], invalid_id),
        ("", &version("../1"), invalid_version),
        ("", &version(&long_version), invalid_version),
        ("DECEPTICON_WORKFLOW_VERSION=1\n", &[], without_id),
        ("DECEPTICON_WORKFLOW_ID=../pentest\n", &[], invalid_id),
        (
            "DECEPTICON_PLANNING_WORKFLOW_VERSION=1\n",
            &[],
            "DECEPTICON_PLANNING_WORKFLOW_VERSION requires DECEPTICON_PLANNING_WORKFLOW_ID",
        ),
    ] {
        let refused = select(file, &[], flags).unwrap_err();
        assert_eq!(refused.to_string(), expected, "{file} {flags:?}");
    }
    assert!(select("", &[], &["--workflow", &long_id[1..]]).is_ok());
    assert!(select("", &[], &version(&long_version[1..])).is_ok());
}
