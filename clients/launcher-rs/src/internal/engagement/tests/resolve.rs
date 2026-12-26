use std::path::Path;

use super::super::workspace::{resolve_existing, resolve_existing_at};
use super::write_roe;

#[cfg(unix)]
fn golden_home(home: &Path) {
    use std::os::unix::fs::symlink;
    for dir in ["workspace/ok-one/plan", "docs/id-1", "docs/id-2"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let ready = r#"{"machine_enforcement":{"in_scope":["a.example"]}}"#;
    write_roe(&home.join("workspace/ok-one"), ready);
    std::fs::write(home.join("workspace/file-one"), "").unwrap();
    std::fs::write(home.join("plainfile"), "").unwrap();
    symlink(home.join("docs"), home.join("linked")).unwrap();
    symlink(home.join("docs/id-1"), home.join("docs/link")).unwrap();
    symlink(home.join("docs/id-1"), home.join("workspace/link-one")).unwrap();
}

#[cfg(unix)]
#[test]
fn existing_engagements_resolve_as_in_go() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    golden_home(home);
    let shown = home.to_string_lossy();
    let golden = super::golden("resolve.json");
    for row in golden["resolve"].as_array().unwrap() {
        let root = row["root"].as_str().unwrap().replace("HOME", &shown);
        match resolve_existing_at(home, row["slug"].as_str().unwrap(), root) {
            Ok(choice) => {
                assert!(row["err"].is_null(), "{row}");
                let workspace = choice.workspace_path.to_string_lossy();
                let found = [
                    choice.assistant_id,
                    choice.engagement,
                    workspace.replace(&*shown, "HOME"),
                    choice.mode,
                    choice.target,
                    choice.authorization_confirmed.to_string(),
                ];
                assert_eq!(found[..], super::strings(&row["choice"]), "{row}");
            }
            Err(error) => {
                let error = error.to_string().replace(&*shown, "HOME");
                assert_eq!(error, row["err"], "{row}");
            }
        }
    }
    for row in golden["slugs"].as_array().unwrap() {
        let checked = super::super::workspace::validate_slug(home, row["slug"].as_str().unwrap());
        let error = checked.err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), row["err"].as_str(), "{row}");
    }
}

#[test]
fn desktop_documents_stay_inside_the_local_home() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let documents = home.join("workspace-id").join("engagement-id");
    let roe =
        r#"{"in_scope":[{"target":"https://example.com"}],"authorization_reference":"contract"}"#;
    write_roe(&documents, roe);
    let choice = resolve_existing_at(home, "target-name", &documents).unwrap();
    assert_eq!(choice.workspace_path, documents);
    assert_eq!(choice.target, "https://example.com");
    assert_eq!(choice.assistant_id, "decepticon");
    let elsewhere = tempfile::tempdir().unwrap();
    for outside in [
        home,
        home.parent().unwrap(),
        &home.join("metadata"),
        &home.join("a").join("b").join("c"),
        elsewhere.path(),
    ] {
        let resolved = resolve_existing_at(home, "target-name", outside);
        assert!(resolved.is_err(), "{}", outside.display());
    }
    assert!(resolve_existing_at(home, "../escape", &documents).is_err());
}

#[test]
fn the_terminal_client_keeps_its_workspace_directory() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace").join("target-name");
    std::fs::create_dir_all(&workspace).unwrap();
    let choice = resolve_existing(home.path(), "target-name").unwrap();
    assert_eq!(choice.workspace_path, workspace);
    assert!(resolve_existing(home.path(), "missing-target").is_err());
}

#[test]
fn a_scope_that_is_not_enforced_does_not_authorize() {
    for document in [
        None,
        Some(r#"{"in_scope":["#),
        Some(r#"{"in_scope":[{"target":"https://example.invalid"}]}"#),
        Some(
            r#"{"in_scope":[{"target":"https://example.invalid"}],"machine_enforcement":{"in_scope":[null,""]}}"#,
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("workspace").join("test-engagement");
        std::fs::create_dir_all(&workspace).unwrap();
        if let Some(document) = document {
            write_roe(&workspace, document);
        }
        let choice = resolve_existing_at(home.path(), "test-engagement", &workspace).unwrap();
        assert!(!choice.authorization_confirmed, "{document:?}");
    }
}
