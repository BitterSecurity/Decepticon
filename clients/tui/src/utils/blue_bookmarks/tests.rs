use super::*;
use crate::env::Env;
use std::fs;
use std::path::Path;
use std::rc::Rc;

struct Fixture {
    root: tempfile::TempDir,
    host: Rc<Host>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("directory");
        let path = |name: &str| paths::text(&root.path().join(name));
        let env = Env::from_pairs([
            ("DECEPTICON_STATE_DIR", path("state")),
            ("DECEPTICON_ENGAGEMENT", "incident-review".into()),
            ("DECEPTICON_WORKSPACE_PATH", path("workspace-a")),
            ("DECEPTICON_BLUE_WORKSPACE", String::new()),
        ]);
        Self {
            host: Host::new(env).expect("host"),
            root,
        }
    }

    fn scope(&self) -> BookmarkScope {
        blue_bookmark_scope(&self.host).expect("scope")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

fn message<T: std::fmt::Debug>(result: Result<T>) -> String {
    result.expect_err("refusal").message
}

fn expect_privacy_refusal(owner: Option<u32>) {
    let fixture = Fixture::new();
    let scope = fixture.scope();
    let refuse = || {
        let results = [
            message(read_as(&scope, owner)),
            message(set_as(&scope, "incident-a", true, owner)),
            message(set_as(&scope, "incident-a", false, owner)),
        ];
        assert!(
            results
                .iter()
                .all(|text| text.contains("private ownership cannot be verified"))
        );
    };
    refuse();
    assert!(!scope.path.exists());
    fs::create_dir_all(&scope.path).expect("directory");
    let existing = scope.path.join("0000000000000001.json");
    fs::write(&existing, "existing private data").expect("file");
    refuse();
    assert_eq!(
        fs::read_to_string(&existing).expect("file"),
        "existing private data"
    );
    assert_eq!(fs::read_dir(&scope.path).expect("directory").count(), 1);
}

/// Covers the original's Windows-policy and unknown-owner cases.
#[test]
fn refuses_persistent_operations_when_the_owner_cannot_be_determined() {
    expect_privacy_refusal(None);
}

#[cfg(not(unix))]
#[test]
fn refuses_persistent_operations_on_this_platform() {
    expect_privacy_refusal(owner());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn first_snapshot(directory: &Path) -> PathBuf {
        let mut names: Vec<_> = fs::read_dir(directory)
            .expect("directory")
            .map(|item| item.expect("entry").path())
            .collect();
        names.sort();
        names.remove(0)
    }

    fn read(scope: &BookmarkScope) -> Vec<String> {
        read_blue_bookmarks(scope)
            .expect("bookmarks")
            .into_iter()
            .collect()
    }

    fn set(scope: &BookmarkScope, id: &str, saved: bool) {
        set_blue_bookmark(scope, id, saved).expect("bookmark");
    }

    fn stage(scope: &BookmarkScope, id: &str) -> store::Staged {
        store::stage(scope, id, true, owner().expect("owner"))
            .expect("stage")
            .expect("change")
    }

    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode");
    }

    #[test]
    fn saves_only_private_ids_persists_and_removes_without_affecting_others() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        set(&scope, "incident-a", true);
        assert_eq!(
            first_snapshot(&scope.path).metadata().expect("stat").mode() & 0o777,
            0o600
        );
        set(&scope, "incident-b", true);
        set(&scope, "incident-a", true);
        assert_eq!(read(&fixture.scope()), ["incident-a", "incident-b"]);
        set(&scope, "incident-a", false);
        assert_eq!(read(&fixture.scope()), ["incident-b"]);
        assert_eq!(
            message(set_blue_bookmark(&scope, "a/b", true)),
            "Invalid Blue incident ID."
        );
    }

    #[test]
    fn limits_the_number_of_bookmarks() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        for index in 0..100 {
            set(&scope, &format!("id-{index}"), true);
        }
        let refused = message(set_blue_bookmark(&scope, "one-more", true));
        assert_eq!(refused, "Bookmark limit reached (100); remove one first.");
    }

    #[test]
    fn isolates_same_name_workspaces_and_refuses_a_file_copied_across_them() {
        let fixture = Fixture::new();
        let first = fixture.scope();
        set(&first, "incident-a", true);
        fixture.host.env.set(
            "DECEPTICON_WORKSPACE_PATH",
            paths::text(&fixture.path("workspace-b")),
        );
        let second = fixture.scope();
        assert!(read(&second).is_empty());
        set(&second, "incident-b", true);
        assert_eq!(read(&first), ["incident-a"]);
        let (source, target) = (first_snapshot(&first.path), first_snapshot(&second.path));
        fs::copy(&source, &target).expect("copy");
        assert!(message(read_blue_bookmarks(&second)).contains("belongs to another workspace"));
        assert!(
            message(set_blue_bookmark(&second, "incident-b", true)).contains("it was not changed")
        );
        assert_eq!(
            fs::read(&target).expect("file"),
            fs::read(&source).expect("file")
        );
        fixture
            .host
            .env
            .set("DECEPTICON_ENGAGEMENT", "different-engagement");
        assert!(read(&fixture.scope()).is_empty());
        fixture.host.env.set("DECEPTICON_ENGAGEMENT", " ");
        assert_eq!(blue_bookmark_scope(&fixture.host), None);
    }

    #[test]
    fn never_reads_linked_or_nonprivate_bookmark_files() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        set(&scope, "incident-a", true);
        let snapshot = first_snapshot(&scope.path);
        let original = fs::read_to_string(&snapshot).expect("file");
        let other = fixture.path("foreign.json");
        fs::write(&other, &original).expect("file");
        chmod(&other, 0o600);
        let refused = || {
            assert!(message(read_blue_bookmarks(&scope)).contains("unsafe"));
            assert!(
                message(set_blue_bookmark(&scope, "incident-b", true))
                    .contains("it was not changed")
            );
            assert_eq!(fs::read_to_string(&other).expect("file"), original);
        };
        fs::remove_file(&snapshot).expect("remove");
        symlink(&other, &snapshot).expect("link");
        refused();
        fs::remove_file(&snapshot).expect("remove");
        symlink(fixture.path("missing.json"), &snapshot).expect("link");
        refused();
        fs::remove_file(&snapshot).expect("remove");
        fs::hard_link(&other, &snapshot).expect("link");
        refused();
        fs::remove_file(&snapshot).expect("remove");
        fs::write(&snapshot, &original).expect("file");
        chmod(&snapshot, 0o644);
        refused();
        chmod(&snapshot, 0o600);
        chmod(scope.path.parent().expect("parent"), 0o755);
        refused();
    }

    #[test]
    fn does_not_silently_reset_a_malformed_bookmark_file() {
        let unknown = r#"{"version":1,"revision":1,"scope":"unknown","ids":"incident-a"}"#;
        for contents in ["{invalid json", unknown, &"x".repeat(33_000)] {
            let fixture = Fixture::new();
            let scope = fixture.scope();
            set(&scope, "incident-a", true);
            let snapshot = first_snapshot(&scope.path);
            fs::write(&snapshot, contents).expect("file");
            assert!(message(read_blue_bookmarks(&scope)).contains("Blue bookmark file is damaged"));
            assert!(
                message(set_blue_bookmark(&scope, "incident-a", false))
                    .contains("it was not changed")
            );
            assert_eq!(fs::read_to_string(&snapshot).expect("file"), contents);
        }
    }

    #[test]
    fn does_not_replace_a_linked_entry_moved_into_the_destination_after_validation() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        set(&scope, "incident-a", true);
        let previous = first_snapshot(&scope.path);
        let original = fs::read_to_string(&previous).expect("file");
        let writer = stage(&scope, "incident-b");
        let destination = writer.destination.clone();
        let foreign = fixture.path("foreign.json");
        fs::write(&foreign, "foreign bookmark state").expect("file");
        symlink(&foreign, &destination).expect("link");
        assert!(message(writer.publish()).contains("this update was not applied"));
        assert_eq!(fs::read_link(&destination).expect("link"), foreign);
        assert_eq!(
            fs::read_to_string(&foreign).expect("file"),
            "foreign bookmark state"
        );
        assert_eq!(fs::read_to_string(&previous).expect("file"), original);
        assert!(message(read_blue_bookmarks(&scope)).contains("unsafe"));
    }

    #[test]
    fn reopens_a_published_bookmark_if_the_writer_exits_before_removing_its_staging_name() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        let writer = stage(&scope, "incident-a");
        writer.publish_and_crash();
        let published = writer.destination.clone();
        assert_eq!(published.metadata().expect("stat").nlink(), 2);
        assert_eq!(read(&scope), ["incident-a"]);
        let extra = fixture.path("extra-link");
        fs::hard_link(&published, &extra).expect("link");
        assert!(message(read_blue_bookmarks(&scope)).contains("unsafe"));
        fs::remove_file(&extra).expect("remove");
        set(&scope, "incident-b", true);
        assert_eq!(read(&scope), ["incident-a", "incident-b"]);
    }

    #[test]
    fn reports_a_concurrent_distinct_add_as_a_conflict_and_preserves_both_after_retry() {
        let fixture = Fixture::new();
        let scope = fixture.scope();
        set(&scope, "incident-original", true);
        let (first, second) = (stage(&scope, "incident-a"), stage(&scope, "incident-b"));
        first.publish().expect("first writer");
        assert!(message(second.publish()).contains("this update was not applied"));
        assert_eq!(read(&scope), ["incident-original", "incident-a"]);
        set(&scope, "incident-b", true);
        assert_eq!(
            read(&scope),
            ["incident-original", "incident-a", "incident-b"]
        );
        let leftovers = fs::read_dir(&scope.path).expect("directory").count();
        assert_eq!(leftovers, 3, "staging files are removed");
    }
}
