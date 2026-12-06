use std::env;
use std::process::Command;

use decepticon_sandbox_web::safety::{SafetyPolicy, allow_private_default, resolve_fail_open};

#[test]
fn public_web_session_overrides_private_and_resolver_opt_ins() {
    match env::var("DECEPTICON_PUBLIC_DEFAULTS_PROBE").as_deref() {
        Ok("public") => {
            assert!(!allow_private_default());
            assert!(!resolve_fail_open());
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("http://127.0.0.1/"),
                (false, "ip_blocked:127.0.0.1".to_owned())
            );
            return;
        }
        Ok("engagement") => {
            assert!(allow_private_default());
            assert!(resolve_fail_open());
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("http://127.0.0.1/"),
                (true, "allow_private".to_owned())
            );
            return;
        }
        _ => {}
    }

    for (mode, public_marker) in [("public", "1"), ("engagement", "0")] {
        let output = Command::new(env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "public_web_session_overrides_private_and_resolver_opt_ins",
            ])
            .env("DECEPTICON_PUBLIC_DEFAULTS_PROBE", mode)
            .env("DECEPTICON_MANAGED_SESSION", "1")
            .env("DECEPTICON_OPEN_WEB_SESSION", public_marker)
            .env("INSANE_ALLOW_PRIVATE", "1")
            .env("INSANE_RESOLVE_FAIL_OPEN", "1")
            .output()
            .expect("run isolated safety defaults test");
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
