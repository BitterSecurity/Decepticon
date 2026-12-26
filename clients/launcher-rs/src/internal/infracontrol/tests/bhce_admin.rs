use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::super::DockerComposeBackend;
use super::super::bhce_admin::{LEGACY_BHCE_ADMIN_PASSWORD, bhce_recreate_enabled};
use super::super::gostd::unquote;
use super::golden;
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::testenv::TestEnv;
use crate::internal::runtime::Runtime;

fn backend(dir: &Path, env: &str) -> DockerComposeBackend {
    let env_file = dir.join(".env");
    std::fs::write(&env_file, env).unwrap();
    let mut backend =
        DockerComposeBackend::with_files(dir.join("compose.yml"), env_file, Runtime::default());
    backend.free_memory = || Ok(1 << 40);
    backend
}

fn admin_env(password: &str) -> String {
    format!("BHCE_DEFAULT_ADMIN_PASSWORD={password}\n")
}

#[test]
fn activation_replaces_the_published_password_only_on_a_new_installation() {
    let _env = TestEnv::lock();
    type Probe = fn() -> Result<bool, Error>;
    let cases: [(&str, Probe, bool); 3] = [
        ("litellm only", || Ok(false), true),
        ("installed legacy", || Ok(true), false),
        (
            "probe unavailable",
            || Err(Error::new("context deadline exceeded")),
            false,
        ),
    ];
    for (name, probe, replaced) in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut backend = backend(dir.path(), &admin_env(LEGACY_BHCE_ADMIN_PASSWORD));
        backend.probe_bhce_installation = Some(Box::new(move |_| probe()));
        let result = backend.prepare_bhce_admin_for_activation(&Context::background());
        let body = std::fs::read_to_string(&backend.env_file).unwrap();
        assert_eq!(
            body.contains(LEGACY_BHCE_ADMIN_PASSWORD),
            !replaced,
            "{name}"
        );
        match result {
            Ok(secret) => {
                assert!(replaced, "{name}");
                assert!(body.contains(&secret) && !secret.is_empty(), "{name}");
            }
            Err(error) => {
                let error = error.to_string();
                assert!(
                    !replaced && error.contains("refusing ad activation"),
                    "{error}"
                );
                assert!(
                    !error.contains("BHCE_RECREATE_DEFAULT_ADMIN=true"),
                    "{error}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_persisted_recreate_flag_is_refused_on_the_selected_runtime() {
    use crate::internal::platform::testenv::write_script;
    let mut env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", dir.path());
    let refusal = "one-time admin recreation";
    let cases = [
        (
            "echo container123",
            r#"'"BHE_RECREATE_DEFAULT_ADMIN=TRUE"'"#,
            refusal,
        ),
        (
            "echo container123",
            r#"'"A=\"b\""' '"BHE_RECREATE_DEFAULT_ADMIN=false"'"#,
            "",
        ),
        (
            "echo container123",
            "'not quoted'",
            "ambiguous BHCE reset state",
        ),
        ("echo one two", "''", "ambiguous BHCE containers"),
        ("true", "''", ""),
        ("exit 3", "''", "cannot inspect existing BHCE container"),
    ];
    for name in ["docker", "podman"] {
        for (listed, inspected, want) in cases {
            let script = format!(
                "#!/bin/sh\ncase \"$*\" in\n  *'ps -aq bhce'*) {listed};;\n  \
                 *'inspect --format'*) printf '%s\\n' {inspected};;\n  *) exit 9;;\nesac\n"
            );
            let bin = write_script(dir.path(), name, &script);
            let bin = bin.to_string_lossy().into_owned();
            let mut backend = backend(dir.path(), "");
            backend.runtime = Runtime {
                name: name.to_owned(),
                bin: bin.clone(),
                engine_bin: bin,
                compose_args: vec!["compose".to_owned()],
                ..Runtime::default()
            };
            let result = backend.reject_persisted_bhce_recreate(&Context::background());
            match result {
                Ok(()) => assert_eq!(want, "", "{listed}"),
                Err(error) => assert!(
                    !want.is_empty() && error.to_string().contains(want),
                    "{listed}: {error}"
                ),
            }
        }
    }
}

#[test]
fn the_recreate_flag_name_is_case_insensitive() {
    for env in [
        &["BHE_RECREATE_DEFAULT_ADMIN=TRUE"][..],
        &["bhe_Recreate_Default_Admin=true"],
        &[
            "bhe_recreate_default_admin=false",
            "BHE_RECREATE_DEFAULT_ADMIN=TRUE",
        ],
        &["BHE_RECREATE_DEFAULT_ADMIN"],
    ] {
        assert!(bhce_recreate_enabled(env), "{env:?}");
    }
    assert!(!bhce_recreate_enabled(&[
        "bhe_recreate_default_admin= FALSE ",
        "OTHER=true"
    ]));
}

#[test]
fn quoted_entries_are_read_back_as_go_does() {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Row {
        quoted: String,
        valid: bool,
        text: String,
    }
    let rows: Vec<Row> = serde_json::from_str(&golden("unquote.json")).unwrap();
    assert!(rows.len() > 10);
    for row in rows {
        let want = row.valid.then_some(row.text);
        assert_eq!(unquote(&row.quoted), want, "{}", row.quoted);
    }
}

#[test]
fn an_installed_admin_must_match_its_persisted_digest() {
    let _env = TestEnv::lock();
    let digests = golden("digests.tsv");
    let (secret, digest) = digests.lines().next().unwrap().split_once('\t').unwrap();
    for (configured, allowed) in [
        (secret, true),
        ("different-secret", false),
        (LEGACY_BHCE_ADMIN_PASSWORD, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut backend = backend(dir.path(), &admin_env(configured));
        backend.probe_bhce_installation = Some(Box::new(|_| Ok(true)));
        let row = format!("argon2|{digest}\n");
        backend.run_bhce_query = Some(Box::new(move |_, _, _| Ok(row.clone().into_bytes())));
        let result = backend.prepare_bhce_admin_for_activation(&Context::background());
        assert_eq!(
            result.ok().as_deref(),
            allowed.then_some(secret),
            "{configured}"
        );
    }
}

#[test]
fn a_changed_env_is_not_proof_for_an_installed_database() {
    let _env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    let mut backend = backend(dir.path(), &admin_env("ChangedOnlyInEnv-123!"));
    let probed = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&probed);
    backend.probe_bhce_installation = Some(Box::new(move |_| {
        seen.store(true, Ordering::SeqCst);
        Ok(true)
    }));
    let result = backend.prepare_bhce_admin_for_activation(&Context::background());
    assert!(result.is_err() && probed.load(Ordering::SeqCst));
}

/// Answers a probe query from the state of a fake database.
fn answer(sql: &str, args: &str, state: [&str; 4]) -> Result<Vec<u8>, Error> {
    assert!(args.contains("exec -T postgres psql") && sql.ends_with('\n'));
    let [database, table, rows, users] = state;
    let result = if sql.contains("pg_database") {
        assert!(args.contains("bhce_db=bloodhound"));
        database
    } else if sql.contains("public.users") {
        users
    } else if sql.contains("to_regclass") {
        table
    } else {
        assert!(sql.contains("public.installations"), "{sql}");
        rows
    };
    if result == "error" {
        return Err(Error::new("probe failed"));
    }
    Ok(format!("{result}\n").into_bytes())
}

#[test]
fn the_installation_probe_covers_every_database_state() {
    let _env = TestEnv::lock();
    for (name, state, want) in [
        ("no database", ["f", "t", "t", "f"], Some(false)),
        ("no table", ["t", "f", "t", "f"], Some(false)),
        ("no rows", ["t", "t", "f", "f"], Some(false)),
        ("partial admin", ["t", "t", "f", "t"], Some(true)),
        ("installed", ["t", "t", "t", "f"], Some(true)),
        ("query failure", ["error", "t", "t", "f"], None),
        ("unexpected answer", ["maybe", "t", "t", "f"], None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut backend = backend(dir.path(), "BHCE_POSTGRES_DB=bloodhound\n");
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        backend.run_bhce_query = Some(Box::new(move |_, args, sql| {
            counter.fetch_add(1, Ordering::SeqCst);
            answer(sql, &args.join(" "), state)
        }));
        let installed = backend.has_bhce_installation(&Context::background());
        assert_eq!(installed.ok(), want, "{name}");
        assert_ne!(calls.load(Ordering::SeqCst), 0, "{name}");
    }
}
