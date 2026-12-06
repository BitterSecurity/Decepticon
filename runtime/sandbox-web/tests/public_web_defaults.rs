use std::env;
use std::process::Command;

use decepticon_sandbox_web::safety::{SafetyPolicy, allow_private_default, resolve_fail_open};
use decepticon_sandbox_web::transport::{HttpGet, WreqHttpGet};
use std::time::Duration;

#[test]
fn public_web_session_overrides_private_and_resolver_opt_ins() {
    match env::var("DECEPTICON_PUBLIC_DEFAULTS_PROBE").as_deref() {
        Ok("public" | "unmanaged_public") => {
            assert!(!allow_private_default());
            assert!(!resolve_fail_open());
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("http://127.0.0.1/"),
                (false, "ip_blocked:127.0.0.1".to_owned())
            );
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("https://sub.localhost/"),
                (false, "host_blocked:sub.localhost".to_owned())
            );
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("https://0x08080808/"),
                (false, "noncanonical_ip:0x08080808".to_owned())
            );
            assert_eq!(
                SafetyPolicy::from_environment().classify_url("https://bücher.invalid/"),
                (true, "public".to_owned())
            );
            let client = WreqHttpGet::with_private_addresses("safari", true).unwrap();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let error =
                runtime.block_on(client.get("http://127.0.0.1/", &[], Duration::from_secs(1)));
            assert_eq!(error.err().as_deref(), Some("ip_blocked:127.0.0.1"));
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

    for (mode, public_marker, managed_marker) in [
        ("public", "1", "1"),
        ("unmanaged_public", "1", "0"),
        ("engagement", "0", "1"),
    ] {
        let output = Command::new(env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "public_web_session_overrides_private_and_resolver_opt_ins",
            ])
            .env("DECEPTICON_PUBLIC_DEFAULTS_PROBE", mode)
            .env("DECEPTICON_MANAGED_SESSION", managed_marker)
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
