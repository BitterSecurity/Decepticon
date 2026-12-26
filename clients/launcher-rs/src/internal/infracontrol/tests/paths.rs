use super::super::{ensure_run_dir, host_socket_path, pid_file_path, stack_name};
use crate::internal::platform::testenv::TestEnv;

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path).unwrap().permissions()) & 0o777
}

#[test]
fn an_absolute_run_dir_replaces_the_one_in_the_shared_home() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let run = other.path().join("run");
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_STACK_NAME", "desktopqa")
        .set("DECEPTICON_OPSCONTROL_RUN_DIR", &run);
    assert_eq!(host_socket_path(), run.join("ops.desktopqa.sock"));
    assert_eq!(pid_file_path(), run.join("opscontrol.desktopqa.pid"));
    ensure_run_dir().unwrap();
    assert!(run.is_dir());
    #[cfg(unix)]
    assert_eq!(mode(&run), 0o700);
    env.set("DECEPTICON_OPSCONTROL_RUN_DIR", "relative-path");
    assert_eq!(
        host_socket_path(),
        home.path().join("run").join("ops.desktopqa.sock")
    );
}

#[cfg(unix)]
#[test]
fn a_world_traversable_run_dir_is_tightened() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_OPSCONTROL_RUN_DIR", "");
    std::fs::create_dir(&run).unwrap();
    std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    ensure_run_dir().unwrap();
    assert_eq!(mode(&run), 0o700);
}

#[test]
fn stack_names_are_reduced_to_safe_characters() {
    let mut env = TestEnv::lock();
    let long = "x".repeat(64);
    for (requested, want) in [
        ("", ""),
        ("stack2", "stack2"),
        ("STACK2", "-----2"),
        ("with space", "with-space"),
        ("a$b", "a-b"),
        ("../../etc", "------etc"),
        (&long, &long[..32]),
    ] {
        env.set("DECEPTICON_STACK_NAME", requested);
        assert_eq!(stack_name(), want, "{requested}");
    }
}
