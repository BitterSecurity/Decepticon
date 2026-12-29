use std::process::Command;

use decepticon_sandbox_web::safety::public_web_session;

pub(crate) fn run_engagement_case_in_child_if_public(name: &str) -> bool {
    if !public_web_session() {
        return false;
    }
    let output = Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", name])
        .env("DECEPTICON_OPEN_WEB_SESSION", "0")
        .output()
        .expect("run engagement transport case");
    assert!(
        output.status.success(),
        "{name}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}
