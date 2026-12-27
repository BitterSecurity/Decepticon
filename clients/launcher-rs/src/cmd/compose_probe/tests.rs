use super::*;
use crate::internal::platform::go::{Command, ErrorKind};

fn shell(script: &'static str) -> impl FnOnce(&Context) -> Output {
    move |ctx| Command::new("/bin/sh", &["-c", script]).combined_output(ctx)
}

const BLOCKED: &str = "exec /bin/sleep 30";

#[test]
fn a_slow_plugin_passes() {
    let slow = "/bin/sleep 3.2; echo Docker Compose version v5.3.1";
    // Three seconds was once the limit.
    let limited = Context::background().with_timeout(Duration::from_secs(3));
    assert!(shell(slow)(&limited).result.is_err());
    assert_eq!(limited.err().unwrap().kind(), ErrorKind::DeadlineExceeded);

    check_compose_version(&Context::background(), "docker", shell(slow)).unwrap();
}

#[test]
fn the_end_of_the_callers_context_is_no_timeout_of_the_check() {
    let limited = Context::background().with_timeout(Duration::from_millis(50));
    let err = check_compose_version(&limited, "docker", shell(BLOCKED)).unwrap_err();
    let want = "docker Compose version check cancelled: context deadline exceeded";
    assert!(
        matches!(&err, ProbeError::Failed(err) if err.to_string() == want),
        "{err:?}"
    );
    assert_eq!(Error::from(err).kind(), ErrorKind::DeadlineExceeded);

    let (cancelled, flag) = Context::background().with_cancel();
    flag.cancel();
    let err = check_compose_version(&cancelled, "docker", shell(BLOCKED)).unwrap_err();
    assert_eq!(Error::from(err).kind(), ErrorKind::Canceled);
}

#[test]
fn a_missing_plugin_is_an_error() {
    let missing = "echo 'docker: unknown command: compose' >&2; exit 1";
    let err = check_compose_version(&Context::background(), "docker", shell(missing));
    let want = "docker Compose is required. Got: docker: unknown command: compose";
    assert_eq!(err, Err(ProbeError::Failed(Error::new(want))));

    let err = check_compose_version(&Context::background(), "podman", shell("exit 3"));
    let want = "podman Compose is required. Got: exit status 3";
    assert_eq!(err, Err(ProbeError::Failed(Error::new(want))));
}

#[test]
fn the_checks_own_timeout_can_be_told_apart() {
    let limit = Duration::from_millis(50);
    let err = check_within(limit, &Context::background(), "docker", shell(BLOCKED)).unwrap_err();
    let want =
        "Compose version discovery timed out; check docker Compose: context deadline exceeded";
    assert!(
        matches!(&err, ProbeError::TimedOut(err) if err.to_string() == want),
        "{err:?}"
    );
    assert_eq!(Error::from(err).kind(), ErrorKind::DeadlineExceeded);
}
