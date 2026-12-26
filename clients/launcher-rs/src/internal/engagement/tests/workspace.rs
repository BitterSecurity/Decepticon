use std::path::Path;
use std::time::{Duration, SystemTime};

use super::super::workspace::{choice_for_engagement, scan_engagements, validate_slug};
use super::{APPROVED, write_roe};

fn bare(home: &Path, slug: &str) {
    std::fs::create_dir_all(home.join("workspace").join(slug)).unwrap();
}

fn with_roe(home: &Path, slug: &str, document: &str) {
    write_roe(&home.join("workspace").join(slug), document);
}

fn ready(home: &Path, slug: &str) -> bool {
    choice_for_engagement(home, slug).authorization_confirmed
}

fn slugs(home: &Path) -> Vec<String> {
    let entries = scan_engagements(home).unwrap();
    entries.into_iter().map(|entry| entry.slug).collect()
}

#[test]
fn a_home_without_workspaces_has_no_engagements() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(scan_engagements(home.path()), Ok(Vec::new()));
}

#[test]
fn only_an_enforced_scope_is_ready() {
    let home = tempfile::tempdir().unwrap();
    with_roe(home.path(), "alpha", APPROVED);
    with_roe(home.path(), "bravo", "{}");
    bare(home.path(), "charlie");
    let mut entries = scan_engagements(home.path()).unwrap();
    entries.sort_by(|a, b| a.slug.cmp(&b.slug));
    let found: Vec<_> = entries.iter().map(|e| (&*e.slug, e.ready)).collect();
    assert_eq!(
        found,
        [("alpha", true), ("bravo", false), ("charlie", false)]
    );
    assert!(entries.iter().all(|entry| !entry.started));
}

#[test]
fn hidden_directories_files_and_links_are_no_engagements() {
    let home = tempfile::tempdir().unwrap();
    for slug in ["visible-engagement", ".sessions", ".scratch"] {
        bare(home.path(), slug);
    }
    let root = home.path().join("workspace");
    std::fs::write(root.join("a-file"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(".scratch"), root.join("a-link")).unwrap();
    assert_eq!(slugs(home.path()), ["visible-engagement"]);
}

#[test]
fn ready_engagements_come_first_then_the_latest() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("workspace");
    let set = |path: &Path, hours: u64| {
        let time = SystemTime::now() - Duration::from_secs(hours * 3600);
        std::fs::File::open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    for (slug, hours) in [("older-ready", 3), ("old-ready", 2)] {
        with_roe(home.path(), slug, APPROVED);
        set(&root.join(slug).join("plan/roe.json"), hours);
    }
    for (slug, hours) in [("b-stale", 9), ("a-stale", 9), ("fresh-incomplete", 0)] {
        bare(home.path(), slug);
        set(&root.join(slug), hours);
    }
    let listed = slugs(home.path());
    assert_eq!(
        listed[..3],
        ["old-ready", "older-ready", "fresh-incomplete"]
    );
    assert_eq!(listed.len(), 5);
}

#[test]
fn other_plan_documents_do_not_enable_red() {
    let home = tempfile::tempdir().unwrap();
    let plan = home.path().join("workspace/complete/plan");
    std::fs::create_dir_all(&plan).unwrap();
    for name in ["roe.json", "conops.json", "deconfliction.json"] {
        std::fs::write(plan.join(name), "{}").unwrap();
    }
    assert!(!ready(home.path(), "complete"));
    assert!(!ready(home.path(), "missing"));
}

#[test]
fn the_choice_is_red_whatever_the_scope() {
    let legacy = r#"{"in_scope":[{"target":"https://legacy.example.com"}],"authorization_reference":"contract","machine_enforcement":{"mode":"enforce","in_scope":[{"target":"https://legacy.example.com","type":"auto"}]}}"#;
    let human = r#"{"in_scope":[{"target":"https://human.example.com"}],"authorization_reference":"contract"}"#;
    let audit = r#"{"machine_enforcement":{"mode":"audit","in_scope":["example.com"]}}"#;
    for (state, document, authorized, target) in [
        ("empty", None, false, ""),
        ("machine", Some(APPROVED), true, "example.com"),
        ("legacy", Some(legacy), true, "https://legacy.example.com"),
        ("audit", Some(audit), true, "example.com"),
        (
            "human-only",
            Some(human),
            false,
            "https://human.example.com",
        ),
        ("changed", Some(r#"{"changed":true}"#), false, ""),
    ] {
        let home = tempfile::tempdir().unwrap();
        bare(home.path(), state);
        if let Some(document) = document {
            with_roe(home.path(), state, document);
        }
        let choice = choice_for_engagement(home.path(), state);
        assert_eq!(
            (&*choice.assistant_id, &*choice.mode),
            ("decepticon", "red")
        );
        assert_eq!(choice.authorization_confirmed, authorized, "{state}");
        assert_eq!(choice.target, target);
        let workspace = home.path().join("workspace").join(state);
        assert_eq!(choice.workspace_path, workspace);
    }
}

#[test]
fn reasonable_slugs_are_accepted() {
    let home = tempfile::tempdir().unwrap();
    for slug in [
        "acme-external-2026",
        "q1-internal",
        "engagement-001",
        "abc123",
    ] {
        assert_eq!(validate_slug(home.path(), slug), Ok(()));
    }
}

#[test]
fn malformed_slugs_are_rejected() {
    let home = tempfile::tempdir().unwrap();
    let long = format!("a{}b", "\0".repeat(64));
    for slug in [
        "ab",
        &long,
        "Acme-2026",
        "acme_2026",
        "-acme",
        "acme-",
        "",
        "../etc",
        "acme/2026",
        "acme™",
    ] {
        assert!(validate_slug(home.path(), slug).is_err(), "{slug:?}");
    }
}

#[test]
fn an_existing_directory_blocks_its_name() {
    let home = tempfile::tempdir().unwrap();
    bare(home.path(), "acme-2026");
    assert!(validate_slug(home.path(), "acme-2026").is_err());
}
