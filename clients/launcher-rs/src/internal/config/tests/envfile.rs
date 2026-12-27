use super::super::envfile::write_env_from_template;
use super::*;

macro_rules! golden {
    ($name:literal) => {
        include_bytes!(concat!("../../../../tests/golden/config/", $name)).as_slice()
    };
}

fn seeded(content: impl AsRef<[u8]>) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

fn backup(path: &Path) -> PathBuf {
    path.with_file_name(".env.bak")
}

#[cfg(unix)]
fn assert_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{}", path.display());
}

#[cfg(not(unix))]
fn assert_private(_path: &Path) {}

#[cfg(unix)]
fn open_to_all(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
}

#[cfg(not(unix))]
fn open_to_all(_path: &Path) {}

#[test]
fn rewrites_match_the_go_launcher() {
    let (_dir, path) = seeded(golden!("env-seed.txt"));
    let now = || std::fs::read(&path).unwrap();
    assert!(migrate_active_compose_profiles(&path).unwrap());
    assert_eq!(now(), golden!("env-migrated.txt"));
    backfill_env_from_embed(&path).unwrap();
    assert_eq!(now(), golden!("env-backfilled.txt"));
    set_env_keys(&path, &env(&[("A", "2")])).unwrap();
    set_env_key(&path, "NEW", "3").unwrap();
    assert_eq!(now(), golden!("env-set.txt"));
    append_env_line(&path, "B", "no").unwrap();
    append_env_line(&path, "LAST", "4").unwrap();
    append_env_line(&path, "LAST", "5").unwrap();
    assert_eq!(now(), golden!("env-appended.txt"));
    let values = env(&[
        ("ANTHROPIC_API_KEY", "k"),
        ("LMSTUDIO_MODEL", "m"),
        ("ZZ", "9"),
    ]);
    write_env_from_embed(&path, &values).unwrap();
    assert_eq!(now(), golden!("env-written.txt"));
}

/// A new installation must not switch on a local server whose model was never
/// loaded, so the template offers these settings only as comments.
#[test]
fn template_keeps_local_providers_commented_out() {
    for (key, _) in ENV_TEMPLATE.split('\n').filter_map(active_setting) {
        for prefix in ["LMSTUDIO_", "CUSTOM_OPENAI_", "OLLAMA_"] {
            assert!(!key.starts_with(prefix), "{key}");
        }
    }
}

#[test]
fn embedded_files_match_the_go_launcher() {
    let go = Path::new(env!("CARGO_MANIFEST_DIR")).join("../launcher/internal/config/env.example");
    assert_eq!(ENV_TEMPLATE, std::fs::read_to_string(go).unwrap());
}

#[test]
fn writing_the_template_uncomments_local_providers() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".env");
    let values = env(&[
        ("LMSTUDIO_API_BASE", "http://host.docker.internal:1234/v1"),
        ("LMSTUDIO_MODEL", "qwen2.5-coder-7b-instruct"),
        ("LMSTUDIO_API_KEY", "lm-studio"),
        ("CUSTOM_OPENAI_API_BASE", "https://gateway.corp.internal/v1"),
        ("CUSTOM_OPENAI_API_KEY", "sk-corp-real-key"),
        ("CUSTOM_OPENAI_MODEL", "gpt-4o-mini"),
    ]);
    write_env_from_embed(&out, &values).unwrap();
    let got = load_env(&out).unwrap();
    for (key, want) in &values {
        assert_eq!(&got[key], want, "{key}");
    }
}

#[test]
fn write_env_fills_a_template_file() {
    let (dir, template) = seeded(
        "# Config\nANTHROPIC_API_KEY=your-anthropic-key-here\nOPENAI_API_KEY=your-openai-key-here\nDECEPTICON_MODEL_PROFILE=eco\n",
    );
    let out = dir.path().join("out").join(".env");
    let values = env(&[
        ("ANTHROPIC_API_KEY", "sk-real-key"),
        ("DECEPTICON_MODEL_PROFILE", "max"),
    ]);
    write_env_from_template(&std::fs::read(template).unwrap(), &out, &values).unwrap();
    let got = load_env(&out).unwrap();
    assert_eq!(got["ANTHROPIC_API_KEY"], "sk-real-key");
    assert_eq!(got["OPENAI_API_KEY"], "your-openai-key-here");
    assert_eq!(got["DECEPTICON_MODEL_PROFILE"], "max");
}

#[test]
fn telemetry_consent_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".env");
    write_env_from_embed(&out, &env(&[("DECEPTICON_TELEMETRY", "basic")])).unwrap();
    let got = load_env(&out).unwrap();
    assert_eq!(got["DECEPTICON_TELEMETRY"], "basic");
    assert!(got.contains_key("DECEPTICON_TELEMETRY_ENDPOINT"));
}

#[test]
fn replacing_an_open_file_makes_it_private() {
    let (_dir, out) = seeded("POSTGRES_PASSWORD=old\n");
    open_to_all(&out);
    write_env_from_embed(&out, &env(&[("POSTGRES_PASSWORD", "generated-secret")])).unwrap();
    assert_private(&out);
}

#[test]
fn backfill_adds_only_missing_settings() {
    let (_dir, out) = seeded("DECEPTICON_TELEMETRY=off\nANTHROPIC_API_KEY=sk-real-user-key\n");
    let added = backfill_env_from_embed(&out).unwrap();
    assert!(
        added
            .iter()
            .any(|key| key == "DECEPTICON_TELEMETRY_ENDPOINT")
    );
    let got = load_env(&out).unwrap();
    assert_ne!(got["DECEPTICON_TELEMETRY_ENDPOINT"], "");
    assert_eq!(got["DECEPTICON_TELEMETRY"], "off");
    assert_eq!(got["ANTHROPIC_API_KEY"], "sk-real-user-key");
    assert!(backup(&out).exists());
    assert!(backfill_env_from_embed(&out).unwrap().is_empty());
    assert!(
        backfill_env_from_embed(out.with_file_name("none"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn set_env_key_replaces_or_appends() {
    let (_dir, out) = seeded("DECEPTICON_TELEMETRY=off\n# a comment\nFOO=bar\n");
    set_env_key(&out, "DECEPTICON_TELEMETRY", "basic").unwrap();
    set_env_key(&out, "NEW_KEY", "val").unwrap();
    let got = load_env(&out).unwrap();
    assert_eq!(got["DECEPTICON_TELEMETRY"], "basic");
    assert_eq!(got["NEW_KEY"], "val");
    assert_eq!(got["FOO"], "bar");
}

#[test]
fn set_env_keys_keeps_other_settings_and_is_private() {
    let (_dir, path) = seeded(
        "POSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n# keep comment\nDECEPTICON_AUTH_PRIORITY=openai_oauth\n",
    );
    open_to_all(&path);
    let updates = env(&[
        ("POSTGRES_PASSWORD", "new-postgres"),
        ("NEO4J_PASSWORD", "new-neo4j"),
        ("LITELLM_MASTER_KEY", "sk-new-master"),
    ]);
    set_env_keys(&path, &updates).unwrap();
    let got = load_env(&path).unwrap();
    for (key, want) in &updates {
        assert_eq!(&got[key], want, "{key}");
    }
    assert_eq!(got["DECEPTICON_AUTH_PRIORITY"], "openai_oauth");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("# keep comment")
    );
    assert_private(&path);
}

#[test]
fn write_env_uncomments_template_lines() {
    let (dir, template) = seeded(
        "# Config\nANTHROPIC_API_KEY=your-anthropic-key-here\n# --- AWS Bedrock ---\n# AWS_ACCESS_KEY_ID=AKIA...\n# AWS_SECRET_ACCESS_KEY=...\n# AWS_REGION=us-east-1\n",
    );
    let out = dir.path().join("out").join(".env");
    let values = env(&[
        ("AWS_ACCESS_KEY_ID", "AKIAIOSFODNN7EXAMPLE"),
        (
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        ),
        ("AWS_REGION", "us-west-2"),
        ("AWS_REGION_NAME", "us-west-2"),
    ]);
    write_env_from_template(&std::fs::read(template).unwrap(), &out, &values).unwrap();
    let got = load_env(&out).unwrap();
    for (key, want) in &values {
        assert_eq!(&got[key], want, "{key}");
    }
}

#[test]
fn migration_comments_out_the_active_line() {
    let content = "# Header\nANTHROPIC_API_KEY=sk-ant-key\n\n# Default C2 server profile.\nCOMPOSE_PROFILES=c2-sliver\n\n# Trailing comment\n";
    let (_dir, path) = seeded(content);
    assert!(migrate_active_compose_profiles(&path).unwrap());
    let out = std::fs::read_to_string(&path).unwrap();
    assert!(!out.contains("\nCOMPOSE_PROFILES=c2-sliver\n"), "{out}");
    assert!(out.contains("[v1.1.8 ADR-0006 migration]"), "{out}");
    assert!(out.contains("was: COMPOSE_PROFILES=c2-sliver"), "{out}");
    assert!(out.contains("ANTHROPIC_API_KEY=sk-ant-key"), "{out}");
    assert_eq!(std::fs::read_to_string(backup(&path)).unwrap(), content);
}

#[test]
fn migration_leaves_a_commented_line() {
    let content = "# COMPOSE_PROFILES=c2-sliver\nANTHROPIC_API_KEY=sk-ant-key\n";
    let (_dir, path) = seeded(content);
    assert!(!migrate_active_compose_profiles(&path).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    assert!(!backup(&path).exists());
}

#[test]
fn migration_is_idempotent() {
    let (_dir, path) = seeded("COMPOSE_PROFILES=c2-sliver,ad\nANTHROPIC_API_KEY=sk-ant-key\n");
    assert!(migrate_active_compose_profiles(&path).unwrap());
    let first = std::fs::read(&path).unwrap();
    assert!(!migrate_active_compose_profiles(&path).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), first);
}

#[test]
fn migration_accepts_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!migrate_active_compose_profiles(dir.path().join(".env")).unwrap());
}

#[test]
fn migration_keeps_the_first_backup() {
    let (_dir, path) = seeded("COMPOSE_PROFILES=c2-sliver\n");
    migrate_active_compose_profiles(&path).unwrap();
    let first = std::fs::read(backup(&path)).unwrap();
    std::fs::write(&path, "COMPOSE_PROFILES=ad\n").unwrap();
    assert!(migrate_active_compose_profiles(&path).unwrap());
    assert_eq!(std::fs::read(backup(&path)).unwrap(), first);
}

#[test]
fn untouched_lines_keep_their_endings() {
    let seed = "A=1\r\nB=2\r\n";
    let (_dir, path) = seeded(seed);
    backfill_env_from_embed(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with(&format!("{seed}\n# --- Backfilled")));
    std::fs::write(&path, seed).unwrap();
    set_env_key(&path, "B", "3").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "A=1\r\nB=3\n");
}
