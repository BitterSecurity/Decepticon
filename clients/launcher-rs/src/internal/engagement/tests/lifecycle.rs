use super::super::lifecycle::{STARTED_MARKER, is_started, mark_started};

#[test]
fn starting_is_recorded_once() {
    let workspace = tempfile::tempdir().unwrap();
    assert!(!is_started(workspace.path()));
    mark_started(workspace.path()).unwrap();
    assert!(is_started(workspace.path()));
    let marker = workspace.path().join("plan").join(STARTED_MARKER);
    let first = std::fs::read_to_string(&marker).unwrap();
    let stamp = first.strip_suffix('\n').unwrap();
    assert!(stamp.ends_with('Z') && stamp.len() == "2026-01-01T00:00:00Z".len());
    assert!(chrono::DateTime::parse_from_rfc3339(stamp).is_ok());

    std::fs::write(&marker, "earlier\n").unwrap();
    mark_started(workspace.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "earlier\n");
}

#[cfg(unix)]
#[test]
fn the_marker_is_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let workspace = tempfile::tempdir().unwrap();
    mark_started(workspace.path()).unwrap();
    let mode = |path: &str| {
        let info = std::fs::metadata(workspace.path().join(path)).unwrap();
        info.permissions().mode() & 0o777
    };
    assert_eq!((mode("plan"), mode("plan/.started")), (0o700, 0o600));
}
