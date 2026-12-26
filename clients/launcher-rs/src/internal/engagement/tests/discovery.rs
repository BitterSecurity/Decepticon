use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use super::super::discovery::{
    DiscoveryConfig, ScopeDiscovery, discover_scope, discovery_note, discovery_zone, in_zone,
};
use super::super::scope_targets::dedupe_scope_targets;
use crate::internal::platform::go::{Context, Error, ErrorKind};
use crate::internal::platform::http::HttpClient;
use crate::internal::platform::testserver::{Reply, reply, serve};

const SECOND: Duration = Duration::from_secs(1);

fn discover(
    ct: impl Fn() -> Reply + Send + Sync + 'static,
    dns: impl Fn() -> Reply + Send + Sync + 'static,
    timeout: Duration,
) -> ScopeDiscovery {
    let config = DiscoveryConfig {
        ct_base_url: serve(move |_| ct()) + "/",
        dns_base_url: serve(move |_| dns()) + "/",
        client: HttpClient::new(5 * SECOND),
    };
    discover_scope(&Context::background(), "decepticon.red", timeout, &config)
}

#[test]
fn only_hosts_of_the_zone_are_recommended() {
    let certificates = r#"[
        {"name_value": "app.decepticon.red\nwww.decepticon.red"},
        {"name_value": "*.staging.decepticon.red"},
        {"name_value": "notdecepticon.red"},
        {"name_value": "decepticon.red.evil.com"},
        {"name_value": "unrelated.example.org"}
    ]"#;
    let hosts = "api.decepticon.red,203.0.113.10\nvpn.decepticon.red,203.0.113.11\n";
    let discovery = discover(
        move || reply(200, certificates),
        move || reply(200, hosts),
        5 * SECOND,
    );
    let expected = [
        "app.decepticon.red",
        "www.decepticon.red",
        "*.staging.decepticon.red",
        "api.decepticon.red",
        "vpn.decepticon.red",
        "*.decepticon.red",
    ];
    assert_eq!(discovery.recommended, expected);
    assert!(discovery.notes.is_empty());
    let (_, dropped) = dedupe_scope_targets(&discovery.recommended).unwrap();
    assert!(dropped.is_empty());
}

#[test]
fn failed_sources_leave_the_glob_and_a_note_each() {
    let discovery = discover(
        || reply(503, ""),
        || reply(200, "API count exceeded"),
        5 * SECOND,
    );
    assert_eq!(discovery.recommended, ["*.decepticon.red"]);
    let expected = ["CT logs unavailable", "passive DNS unavailable"];
    assert_eq!(discovery.notes, expected);
}

#[test]
fn one_failed_source_keeps_the_results_of_the_other() {
    let discovery = discover(
        || reply(200, r#"[{"name_value": "ct.decepticon.red"}]"#),
        || reply(429, ""),
        5 * SECOND,
    );
    let expected = ["ct.decepticon.red", "*.decepticon.red"];
    assert_eq!(discovery.recommended, expected);
    assert_eq!(discovery.notes, ["passive DNS unavailable"]);
}

#[test]
fn slow_sources_do_not_hold_the_operator() {
    let slow = |body: &'static str| {
        move || {
            std::thread::sleep(3 * SECOND);
            reply(200, body)
        }
    };
    let started = Instant::now();
    let discovery = discover(
        slow(r#"[{"name_value": "late.decepticon.red"}]"#),
        slow("late.decepticon.red,203.0.113.9\n"),
        SECOND / 2,
    );
    assert!(started.elapsed() < 2 * SECOND);
    assert_eq!(discovery.recommended, ["*.decepticon.red"]);
    let expected = [
        "CT logs unavailable (timed out)",
        "passive DNS unavailable (timed out)",
    ];
    assert_eq!(discovery.notes, expected);
}

#[test]
fn both_sources_are_asked_at_once() {
    let (started, dns_started) = mpsc::channel();
    let (started, dns_started) = (Mutex::new(started), Mutex::new(dns_started));
    let in_time = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&in_time);
    let discovery = discover(
        move || {
            let waited = dns_started.lock().unwrap().recv_timeout(4 * SECOND);
            seen.store(waited.is_ok(), Ordering::SeqCst);
            reply(503, "")
        },
        move || {
            started.lock().unwrap().send(()).unwrap();
            reply(200, "api.decepticon.red,203.0.113.10\n")
        },
        5 * SECOND,
    );
    assert!(in_time.load(Ordering::SeqCst));
    assert_eq!(discovery.recommended[0], "api.decepticon.red");
    assert_eq!(discovery.notes, ["CT logs unavailable"]);
}

#[test]
fn a_zone_matches_on_a_label_boundary() {
    for (host, matches) in [
        ("decepticon.red", true),
        ("app.decepticon.red", true),
        ("notdecepticon.red", false),
        ("decepticon.red.evil.com", false),
        ("DECEPTICON.RED.", true),
    ] {
        assert_eq!(in_zone(host, "decepticon.red"), matches, "{host}");
    }
}

#[test]
fn without_a_zone_nothing_is_asked() {
    let config = DiscoveryConfig {
        ct_base_url: serve(|request| panic!("asked for {}", request.line)),
        ..DiscoveryConfig::default()
    };
    let found = discover_scope(&Context::background(), "", SECOND, &config);
    assert_eq!(found, ScopeDiscovery::default());
}

#[test]
fn the_first_plain_hostname_is_the_zone() {
    for (targets, zone) in [
        (&["decepticon.red"][..], "decepticon.red"),
        (&["10.0.0.0/24", "app.decepticon.red"], "app.decepticon.red"),
        (
            &["*.decepticon.red", "vpn.decepticon.red"],
            "vpn.decepticon.red",
        ),
        (&["app.decepticon.red", "10.0.0.5"], "app.decepticon.red"),
        (&["10.0.0.0/24", "203.0.113.7"], ""),
        (&["*.decepticon.red"], ""),
    ] {
        let targets: Vec<String> = targets.iter().map(ToString::to_string).collect();
        assert_eq!(discovery_zone(&targets), zone);
    }
}

#[test]
fn notes_omit_transport_details() {
    let text = "Get \"https://crt.sh/?q=private.example.com\": context deadline exceeded";
    let timed_out = Error::with_kind(ErrorKind::DeadlineExceeded, text);
    let note = discovery_note("CT logs", &timed_out);
    assert_eq!(note, "CT logs unavailable (timed out)");
    let refused = discovery_note("CT logs", &Error::new(text));
    assert_eq!(refused, "CT logs unavailable");
}
