use std::path::Path;

use super::super::record_engagement_workspace;
use super::super::workspace::engagement_workspace;
use crate::internal::engagement::resolve_existing_at;
use crate::internal::platform::testenv::TestEnv;

fn home(env: &mut TestEnv) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_OPSCONTROL_RUN_DIR", home.path().join("run"));
    home
}

#[test]
fn the_legacy_directory_of_an_engagement_is_used() {
    let mut env = TestEnv::lock();
    let home = home(&mut env);
    let wanted = home.path().join("workspace").join("sample-engagement");
    std::fs::create_dir_all(&wanted).unwrap();
    assert_eq!(
        engagement_workspace("sample-engagement").unwrap(),
        wanted.canonicalize().unwrap()
    );
}

#[cfg(unix)]
#[test]
fn escapes_and_missing_directories_are_refused() {
    let mut env = TestEnv::lock();
    let home = home(&mut env);
    let outside = tempfile::tempdir().unwrap();
    let root = home.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("linked-engagement")).unwrap();
    for slug in ["../outside", "linked-engagement", "missing-engagement"] {
        assert!(engagement_workspace(slug).is_err(), "{slug}");
    }
}

fn directory(root: &Path) -> std::path::PathBuf {
    let path = root.join("workspace-id").join("engagement-id");
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn a_recorded_choice_wins_and_must_lie_in_the_home() {
    let mut env = TestEnv::lock();
    let home = home(&mut env);
    let wanted = directory(home.path());
    let choice = resolve_existing_at(home.path(), "target-name", &wanted).unwrap();
    record_engagement_workspace(&choice.engagement, &choice.workspace_path).unwrap();
    let resolved = wanted.canonicalize().unwrap();
    assert_eq!(engagement_workspace("target-name").unwrap(), resolved);
    let outside = tempfile::tempdir().unwrap();
    let nested = wanted.join("nested");
    std::fs::create_dir(&nested).unwrap();
    for refused in [
        directory(outside.path()),
        nested,
        home.path().join("run"),
        "a/b".into(),
    ] {
        let result = record_engagement_workspace("target-name", &refused);
        assert!(result.is_err(), "{}", refused.display());
    }
    assert_eq!(engagement_workspace("target-name").unwrap(), resolved);
}
