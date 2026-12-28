use std::path::PathBuf;

use super::*;
use crate::internal::platform::testenv::TestEnv;

mod auth;
mod envfile;
mod providers;

const REAL_ANTHROPIC_KEY: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
const REAL_KEY: &str = "AbCdEfGhIjKlMnOpQrStUvWx";
const LONG_KEY: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
const SECRET_40: &str = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd";

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// An empty home directory that every home variable points at.
fn temp_home() -> (tempfile::TempDir, TestEnv) {
    let home = tempfile::tempdir().unwrap();
    let mut env = TestEnv::lock();
    env.set_home(home.path());
    (home, env)
}

fn write_home_file(home: &Path, rel: &str, content: &str) -> PathBuf {
    let path = home.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn parse_env_line_cases() {
    let cases = [
        ("KEY=value", Some(("KEY", "value"))),
        ("KEY=\"quoted value\"", Some(("KEY", "quoted value"))),
        ("KEY='single quoted'", Some(("KEY", "single quoted"))),
        ("KEY=", Some(("KEY", ""))),
        ("# comment", None),
        ("", None),
        ("NOEQUALS", None),
        ("KEY=value with spaces", Some(("KEY", "value with spaces"))),
        ("KEY=\"", Some(("KEY", "\""))),
        ("KEY=\"mixed'", Some(("KEY", "\"mixed'"))),
    ];
    for (line, want) in cases {
        assert_eq!(parse_env_line(line), want, "{line}");
    }
}

#[test]
fn load_env_reads_active_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_home_file(
        dir.path(),
        ".env",
        "# Comment\nANTHROPIC_API_KEY=sk-ant-real-key\nOPENAI_API_KEY=your-openai-key-here\nDECEPTICON_MODEL_PROFILE=eco\n\n# Another comment\nDECEPTICON_AUTH_PRIORITY=anthropic_api\n",
    );
    let got = load_env(&path).unwrap();
    assert_eq!(got["ANTHROPIC_API_KEY"], "sk-ant-real-key");
    assert_eq!(got["DECEPTICON_MODEL_PROFILE"], "eco");
    assert_eq!(got.len(), 4);
}

#[test]
fn load_env_reports_missing_and_overlong_files() {
    let dir = tempfile::tempdir().unwrap();
    let missing = load_env(dir.path().join("none")).unwrap_err();
    assert!(missing.is_not_found());
    assert!(missing.to_string().starts_with("open env file: open "));
    let path = write_home_file(dir.path(), ".env", &"x".repeat(70_000));
    assert_eq!(
        load_env(path).unwrap_err().to_string(),
        "read env file: bufio.Scanner: token too long"
    );
}

#[test]
fn decepticon_home_prefers_the_variable() {
    let (home, mut vars) = temp_home();
    vars.set("DECEPTICON_HOME", "/custom/path");
    assert_eq!(decepticon_home(), Path::new("/custom/path"));
    assert_eq!(env_path(), Path::new("/custom/path/.env"));
    vars.set("DECEPTICON_HOME", "");
    assert_eq!(decepticon_home(), home.path().join(".decepticon"));
    assert!(!env_exists());
}

#[test]
fn get_falls_back() {
    let env = env(&[("KEY", "val"), ("EMPTY", "")]);
    assert_eq!(get(&env, "KEY", "default"), "val");
    assert_eq!(get(&env, "MISSING", "default"), "default");
    assert_eq!(get(&env, "EMPTY", "default"), "default");
}

#[test]
fn startup_timeout_is_normalized() {
    let mut vars = TestEnv::lock();
    for (value, want) in [
        ("", "600"),
        ("90", "90"),
        ("+0090", "90"),
        ("0", "600"),
        ("-5", "600"),
        (" 90", "600"),
        ("ten", "600"),
    ] {
        vars.set("DECEPTICON_STARTUP_TIMEOUT_SECONDS", value);
        assert_eq!(startup_timeout_seconds(), want, "{value:?}");
    }
}

fn secret_values(secrets: &InstallationSecrets) -> [(&str, usize); 9] {
    [
        (&secrets.litellm_master_key, 67),
        (&secrets.litellm_salt_key, 67),
        (&secrets.quantum_api_token, 64),
        (&secrets.postgres_password, 48),
        (&secrets.neo4j_password, 64),
        (&secrets.bhce_postgres_password, 48),
        (&secrets.bhce_neo4j_password, 64),
        (&secrets.bhce_default_admin_password, 40),
        (&secrets.bhce_jwt_signing_key, 64),
    ]
}

#[test]
fn installation_secrets_are_not_defaults() {
    let secrets = new_installation_secrets().unwrap();
    assert_ne!(secrets.litellm_master_key, "sk-decepticon-master");
    assert_ne!(secrets.postgres_password, "decepticon");
    assert_ne!(
        secrets.bhce_default_admin_password,
        "DecepticonBhceLocal2026!"
    );
    assert!(secrets.litellm_master_key.starts_with("sk-"));
    assert!(secrets.litellm_salt_key.starts_with("sk-"));
    assert!(secrets.bhce_default_admin_password.starts_with("Bhce-"));
    assert!(secrets.bhce_default_admin_password.ends_with("-9!"));
    for (value, want) in secret_values(&secrets) {
        assert_eq!(value.len(), want);
    }
}

#[test]
fn installation_secrets_are_independent() {
    let (first, second) = (
        new_installation_secrets().unwrap(),
        new_installation_secrets().unwrap(),
    );
    let values: std::collections::BTreeSet<&str> = secret_values(&first)
        .into_iter()
        .chain(secret_values(&second))
        .map(|(value, _)| value)
        .collect();
    assert_eq!(values.len(), 18);
}
