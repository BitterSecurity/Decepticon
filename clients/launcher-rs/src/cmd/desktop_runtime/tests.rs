use std::collections::BTreeMap;

use serde::Deserialize;

use super::*;
use crate::cmd::testing::desktop_env;

#[derive(Deserialize)]
struct Row {
    env: BTreeMap<String, String>,
    error: String,
    overlay: String,
    key: String,
}

/// `desktop_runtime.json` holds what Go makes of each selection.
#[test]
fn selections_and_overlays_match_go() {
    let golden = include_str!("../../../tests/golden/cmd/desktop_runtime.json");
    let rows: Vec<Row> = serde_json::from_str(golden).unwrap();
    for row in rows {
        let pairs: Vec<_> = row.env.iter().map(|(k, v)| (k.as_str(), v)).collect();
        let _env = desktop_env(&pairs);
        let home = tempfile::tempdir().unwrap();
        let written = parse_desktop_runtime(true).and_then(|selected| {
            let Some(selected) = selected else {
                return Ok((String::new(), String::new()));
            };
            let path = write_desktop_runtime_overlay(home.path(), &selected)?;
            let text = std::fs::read_to_string(path).unwrap();
            Ok((selected.key_env.to_owned(), text))
        });
        match written {
            Ok((key, overlay)) => {
                assert_eq!(row.error, "", "{pairs:?}");
                assert_eq!((key, overlay), (row.key, row.overlay), "{pairs:?}");
            }
            Err(err) => {
                assert_eq!(err.to_string(), row.error, "{pairs:?}");
                assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
            }
        }
    }
}

#[test]
fn only_a_service_start_reads_the_selection() {
    let _env = desktop_env(&[("PROVIDER", "openai")]);
    assert!(parse_desktop_runtime(false).unwrap().is_none());
    assert!(parse_desktop_runtime(true).is_err());
}

#[test]
fn the_api_key_stays_out_of_files_and_debug_output() {
    let key = "test-key-with-enough-characters";
    let _env = desktop_env(&[
        ("PROVIDER", "vercel"),
        ("MODEL", "vercel/anthropic/claude-sonnet-4"),
        ("API_KEY", key),
    ]);
    let selected = parse_desktop_runtime(true).unwrap().unwrap();
    assert_eq!(selected.secret, key);
    assert!(!format!("{selected:?}").contains(key));
    let home = tempfile::tempdir().unwrap();
    let path = write_desktop_runtime_overlay(home.path(), &selected).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains(key));
    assert!(text.contains("VERCEL_AI_GATEWAY_API_KEY: ${DECEPTICON_DESKTOP_API_KEY:"));
}

#[test]
fn an_account_file_belongs_to_one_subscription() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("account.json");
    std::fs::write(&profile, r#"{"tokens":{}}"#).unwrap();
    let mut env = desktop_env(&[("PROVIDER", "chatgpt"), ("MODEL", "auth/gpt-5")]);
    env.set("DECEPTICON_DESKTOP_AUTH_FILE", &profile);
    let selected = parse_desktop_runtime(true).unwrap().unwrap();
    assert_eq!(selected.auth_file.as_ref(), Some(&profile));

    let volumes = [
        "CODEX_AUTH_VOLUME",
        "CLAUDE_CREDENTIALS_VOLUME",
        "GROK_AUTH_VOLUME",
    ];
    for name in volumes {
        env.set(name, "unselected");
    }
    let without_account = DesktopModelRuntime {
        auth_file: None,
        ..selected.clone()
    };
    apply_desktop_account_file(Some(&without_account), "fallback");
    apply_desktop_account_file(None, "fallback");
    assert_eq!(volumes.map(getenv), ["unselected"; 3]);
    apply_desktop_account_file(Some(&selected), "fallback");
    let profile = profile.to_str().unwrap();
    assert_eq!(volumes.map(getenv), [profile, "fallback", "fallback"]);

    let large = home.path().join("large");
    let sparse = std::fs::File::create(&large).unwrap();
    sparse.set_len(MAX_ACCOUNT_FILE + 1).unwrap();
    for unusable in [home.path(), &large, &home.path().join("missing")] {
        env.set("DECEPTICON_DESKTOP_AUTH_FILE", unusable);
        assert!(parse_desktop_runtime(true).is_err(), "{unusable:?}");
    }
    #[cfg(unix)]
    {
        let link = home.path().join("link");
        std::os::unix::fs::symlink(profile, &link).unwrap();
        env.set("DECEPTICON_DESKTOP_AUTH_FILE", &link);
        assert!(parse_desktop_runtime(true).is_err());
    }
}
