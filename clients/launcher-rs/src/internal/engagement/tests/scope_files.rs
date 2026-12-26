use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::Value;

use super::super::direct_scope::{
    ScopeOptions, build_roe_document, create_direct_engagement, write_draft_scope,
};
use super::super::lifecycle::mark_started;
use super::super::scope_preview::render_scope_preview;
use super::super::scope_read::{read_scope_options, read_scope_summary, read_scope_targets};
use super::super::scope_targets::{ScopeLists, build_scope_lists};
use super::{golden, latin, rows, shared_testdata, strings, write_roe};

fn day(year: i32, month: u32, day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, 0, 0, 0).unwrap()
}

fn in_scope(target: &str) -> ScopeLists {
    ScopeLists {
        in_scope: vec![target.to_owned()],
        ..ScopeLists::default()
    }
}

fn options(row: &Value) -> ScopeOptions {
    ScopeOptions {
        window_days: row["days"].as_i64().unwrap(),
        forbidden_destinations: strings(&row["forbidden"]),
        allow_cloud_metadata: row["cloud"].as_bool().unwrap(),
        allow_sensitive_tlds: row["tlds"].as_bool().unwrap(),
    }
}

#[test]
fn documents_and_previews_match_go() {
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 22, 59, 58).unwrap();
    for row in rows("documents.json") {
        // Only Go can tell a missing out-of-scope list from an empty one, and
        // the function that builds the lists never leaves it missing.
        if row["out_nil"] == true {
            continue;
        }
        let lists = ScopeLists {
            in_scope: strings(&row["in"]),
            out_of_scope: strings(&row["out"]),
            dropped: strings(&row["dropped"]),
        };
        let options = options(&row["options"]);
        let document = build_roe_document("acme-2026", &lists, &options, now).unwrap();
        assert_eq!(document, row["document"]);
        let preview = render_scope_preview("acme-2026", &lists, &options);
        assert_eq!(preview, row["preview"]);
    }
}

#[test]
fn the_document_matches_the_shared_preflight_fixture() {
    let lists = ScopeLists {
        in_scope: vec!["example.test".into(), "app.example.test".into()],
        out_of_scope: vec!["admin.example.test".into()],
        dropped: Vec::new(),
    };
    let now = day(2026, 12, 15);
    let document = build_roe_document("work-123", &lists, &ScopeOptions::default(), now);
    let fixture = std::fs::read_to_string(shared_testdata("go-direct-roe.json")).unwrap();
    assert_eq!(document.unwrap(), fixture);
}

#[test]
fn an_unrepresentable_window_is_refused() {
    let options = ScopeOptions {
        window_days: i64::MAX,
        ..ScopeOptions::default()
    };
    let error = build_roe_document("a", &in_scope("a"), &options, day(2026, 1, 1)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "encode direct scope: the authorized window is too long"
    );
}

#[test]
fn scopes_read_back_as_in_go() {
    for row in rows("scope_reads.json") {
        let root = tempfile::tempdir().unwrap();
        write_roe(root.path(), latin(&row["document"]));
        let summary = read_scope_summary(root.path());
        let expected = &row["summary"];
        assert_eq!(summary.target, expected["target"], "{row}");
        assert_eq!(summary.in_count, expected["in"], "{row}");
        assert_eq!(summary.deny_count, expected["deny"], "{row}");
        assert_eq!(summary.enforced, expected["enforced"], "{row}");
        let expected = (strings(&row["in"]), strings(&row["out"]));
        assert_eq!(read_scope_targets(root.path()), expected, "{row}");
        let expected = options(&row["options"]);
        assert_eq!(read_scope_options(root.path()), expected, "{row}");
    }
}

#[test]
fn creation_compiles_the_scope_and_authorizes_it() {
    let home = tempfile::tempdir().unwrap();
    let targets = "https://example.com/login, *.corp.example.com";
    let lists = build_scope_lists(targets, "secret.corp.example.com").unwrap();
    let options = ScopeOptions::default();
    let now = day(2026, 10, 18);
    let choice = create_direct_engagement(home.path(), "direct-test", &lists, &options, now);
    let choice = choice.unwrap();
    assert_eq!(
        (&*choice.mode, &*choice.assistant_id, &*choice.target),
        ("red", "decepticon", "example.com")
    );
    assert!(choice.authorization_confirmed);
    assert!(read_scope_summary(&choice.workspace_path).enforced);
    assert!(!choice.workspace_path.join(".red-approved").exists());
    let raw = std::fs::read(choice.workspace_path.join("plan/roe.json")).unwrap();
    let document: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(document["engagement_name"], "direct-test");
    let machine = &document["machine_enforcement"];
    assert_eq!(
        strings(&machine["in_scope"]),
        ["example.com", "*.corp.example.com"]
    );
    assert_eq!(
        strings(&machine["out_of_scope"]),
        ["secret.corp.example.com"]
    );
    assert_eq!(machine["authorized_windows"].as_array().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_new_engagement_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let options = ScopeOptions::default();
    let choice =
        create_direct_engagement(home.path(), "private", &in_scope("a"), &options, Utc::now())
            .unwrap();
    for (path, mode) in [
        ("..", 0o700),
        (".", 0o700),
        ("plan", 0o700),
        ("plan/roe.json", 0o600),
    ] {
        let info = std::fs::metadata(choice.workspace_path.join(path)).unwrap();
        assert_eq!(info.permissions().mode() & 0o777, mode, "{path}");
    }
}

#[test]
fn creation_without_a_usable_target_leaves_no_workspace() {
    for targets in ["", "*.", "   ", "..", "엘리스.io"] {
        let error = build_scope_lists(targets, "").unwrap_err().to_string();
        assert!(!error.is_empty(), "{targets}");
    }
    let home = tempfile::tempdir().unwrap();
    let nothing = ScopeLists::default();
    let options = ScopeOptions::default();
    let created = create_direct_engagement(home.path(), "invalid", &nothing, &options, Utc::now());
    assert!(created.is_err());
    assert!(!home.path().join("workspace").exists());
}

#[test]
fn creation_keeps_an_existing_scope() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("workspace/existing-test");
    write_roe(&root, super::APPROVED);
    let lists = build_scope_lists("https://different.example.com", "").unwrap();
    let options = ScopeOptions::default();
    let created =
        create_direct_engagement(home.path(), "existing-test", &lists, &options, Utc::now());
    let error = created.unwrap_err().to_string();
    assert!(error.contains("already exists"), "{error}");
    let after = std::fs::read_to_string(root.join("plan/roe.json")).unwrap();
    assert_eq!(after, super::APPROVED);
}

#[test]
fn creation_follows_the_shared_target_vectors() {
    let raw = std::fs::read(shared_testdata("roe-target-vectors.json")).unwrap();
    let vectors: Value = serde_json::from_slice(&raw).unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for (index, case) in cases.iter().enumerate() {
        let home = tempfile::tempdir().unwrap();
        let slug = format!("vector-{index:02}");
        let targets = strings(&case["targets"]).join("\n");
        let out_of_scope = strings(&case["out_of_scope"]).join("\n");
        let lists = build_scope_lists(&targets, &out_of_scope).unwrap();
        let options = ScopeOptions::default();
        let choice =
            create_direct_engagement(home.path(), &slug, &lists, &options, Utc::now()).unwrap();
        let raw = std::fs::read(choice.workspace_path.join("plan/roe.json")).unwrap();
        let document: Value = serde_json::from_slice(&raw).unwrap();
        let machine = &document["machine_enforcement"];
        assert_eq!(machine["in_scope"], case["in_scope"], "{case}");
        assert_eq!(machine["out_of_scope"], case["out"], "{case}");
    }
}

#[test]
fn a_draft_can_be_edited_until_the_engagement_starts() {
    let home = tempfile::tempdir().unwrap();
    let (home, slug) = (home.path(), "acme-ext");
    let options = ScopeOptions::default();
    let choice =
        create_direct_engagement(home, slug, &in_scope("a.example.com"), &options, Utc::now());
    let root = choice.unwrap().workspace_path;
    let read = || std::fs::read_to_string(root.join("plan/roe.json")).unwrap();

    let mut edited = in_scope("b.example.com");
    edited.out_of_scope.push("admin.example.com".to_owned());
    write_draft_scope(home, slug, &edited, &options, Utc::now()).unwrap();
    let draft = read();
    assert!(draft.contains("b.example.com") && draft.contains("admin.example.com"));
    assert!(!draft.contains("a.example.com"));

    mark_started(&root).unwrap();
    let late = write_draft_scope(home, slug, &in_scope("c.example.com"), &options, Utc::now());
    assert!(late.unwrap_err().to_string().contains("locked"));
    assert_eq!(read(), draft);
}

#[test]
fn a_draft_keeps_at_least_one_target() {
    let home = tempfile::tempdir().unwrap();
    let options = ScopeOptions::default();
    let lists = in_scope("x.example.com");
    create_direct_engagement(home.path(), "empty-scope", &lists, &options, Utc::now()).unwrap();
    let empty = ScopeLists::default();
    let written = write_draft_scope(home.path(), "empty-scope", &empty, &options, Utc::now());
    assert!(written.is_err());
}

#[test]
fn options_are_written_and_read_back() {
    let home = tempfile::tempdir().unwrap();
    let options = ScopeOptions {
        window_days: 14,
        forbidden_destinations: vec!["metadata.internal".to_owned()],
        allow_cloud_metadata: true,
        allow_sensitive_tlds: false,
    };
    let lists = in_scope("a.example.com");
    let now = day(2026, 1, 1);
    let choice = create_direct_engagement(home.path(), "opt-eng", &lists, &options, now).unwrap();
    let document = std::fs::read_to_string(choice.workspace_path.join("plan/roe.json")).unwrap();
    for wanted in [
        "metadata.internal",
        r#""allow_cloud_metadata": true"#,
        "2026-01-15T00:00:00Z",
    ] {
        assert!(document.contains(wanted), "{document}");
    }
    assert!(!document.contains("allow_sensitive_tlds"));
    assert_eq!(read_scope_options(&choice.workspace_path), options);
}

#[cfg(unix)]
#[test]
fn refused_drafts_read_as_in_go() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    std::fs::create_dir_all(home.join("workspace/ok-one/plan")).unwrap();
    std::fs::write(home.join("workspace/file-one"), "").unwrap();
    mark_started(home.join("workspace/ok-one")).unwrap();
    let options = ScopeOptions::default();
    let (one, none) = (in_scope("a"), ScopeLists::default());
    let create = |slug: &str, lists: &ScopeLists| {
        let created = create_direct_engagement(home, slug, lists, &options, Utc::now());
        created.unwrap_err().to_string()
    };
    let draft = |slug: &str, lists: &ScopeLists| {
        let written = write_draft_scope(home, slug, lists, &options, Utc::now());
        written.unwrap_err().to_string()
    };
    let expected = &golden("resolve.json")["drafts"];
    for (name, error) in [
        ("no_scope", create("new-one", &none)),
        ("over_file", create("file-one", &one)),
        ("locked", draft("ok-one", &one)),
        ("bad_slug", draft("../x", &one)),
        ("empty", draft("ok-one", &none)),
        ("not_a_dir", draft("file-one", &one)),
    ] {
        let error = error.replace(&*home.to_string_lossy(), "HOME");
        assert_eq!(error, expected[name], "{name}");
    }
}
