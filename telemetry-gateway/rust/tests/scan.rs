//! The cases of `../test/tierc.test.ts`.

use decepticon_telemetry_gateway::json::utf16;
use decepticon_telemetry_gateway::tierc::scan_text;

fn class(text: &str) -> Option<&'static str> {
    scan_text(&utf16(text))
}

#[test]
fn forbidden_content_is_found() {
    for (expected, text) in [
        ("ipv4", "10.0.0.5"),
        ("ipv4", "scan 192.168.1.1 please"),
        ("ipv6", "fe80::1ff:fe23:4567:890a"),
        ("domain", "target.example.com"),
        ("url", "exfil to https://evil.example/x"),
        ("email", "admin@corp.internal"),
        ("ipv6", "00:1b:44:11:3a:b7"),
        ("aws_access_key", "AKIAIOSFODNN7EXAMPLE"),
        ("jwt", "eyJhbGciOi.eyJzdWIiOiI.SflKxwRJSMeKKF2QT4"),
        ("private_key", "-----BEGIN RSA PRIVATE KEY-----"),
        ("user_pass", "admin:hunter2@db"),
        (
            "opaque_blob",
            "wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYabcd1234",
        ),
        ("domain", "pivot to app.corp.internal"),
        ("ipv4", "ESXI10.10.0.95"),
        ("ipv4", "veeam 10.10.0.51"),
        ("ipv6", "2001:db8:85a3:8d3:1319:8a2e:370:7348"),
    ] {
        assert_eq!(class(text), Some(expected), "{text}");
    }
}

#[test]
fn clean_content_passes() {
    for text in [
        "nmap",
        "CWE-89",
        "CVE-2021-44228",
        "T1046",
        "1.1.13",
        "x86_64",
        "3.13",
        "json.load(<DOMAIN_1>)",
        "print(os.uname().nodename)",
        "GraphDatabase.driver('bolt://neo4j:7687')",
        "version 1.2.3 build 4",
        "1.10.10.0.95.7",
        "\"saved_at\": \"2026-07-21T21:35:00\"",
        "completed at 21:35:00 UTC",
    ] {
        assert_eq!(class(text), None, "{text}");
    }
}
