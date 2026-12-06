use std::env;
use std::process::Command;

use decepticon_sandbox_web::safety::{SafetyPolicy, allow_private_default, resolve_fail_open};

#[test]
fn public_web_session_overrides_private_and_resolver_opt_ins() {
    if env::var_os("DECEPTICON_PUBLIC_DEFAULTS_PROBE").is_some() {
        assert!(!allow_private_default());
        assert!(!resolve_fail_open());
        assert_eq!(
            SafetyPolicy::from_environment().classify_url("http://127.0.0.1/"),
            (false, "ip_blocked:127.0.0.1".to_owned())
        );
        return;
    }

    let output = Command::new(env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "public_web_session_overrides_private_and_resolver_opt_ins",
        ])
        .env("DECEPTICON_PUBLIC_DEFAULTS_PROBE", "1")
        .env("DECEPTICON_MANAGED_SESSION", "1")
        .env("DECEPTICON_OPEN_WEB_SESSION", "1")
        .env("INSANE_ALLOW_PRIVATE", "1")
        .env("INSANE_RESOLVE_FAIL_OPEN", "1")
        .output()
        .expect("run isolated public-web test");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
