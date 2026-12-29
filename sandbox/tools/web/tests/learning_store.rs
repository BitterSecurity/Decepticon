use chrono::{TimeZone, Utc};
use decepticon_sandbox_web::learning::{LearningStore, is_real_failure, key_for};
use serde_json::{Value, json};
use tempfile::tempdir;

#[test]
fn python_recorded_keys_and_failure_classes() {
    let url = "https://User:Pass@Example.COM:443/path?x=1";
    assert_eq!(key_for(url, "mobile"), "user:pass@example.com:443::mobile");
    assert_eq!(key_for(url, "auto"), "user:pass@example.com:443::desktop");
    assert_eq!(key_for("", "desktop"), "::desktop");
    for reason in ["exhausted", "challenge", "blocked"] {
        assert!(is_real_failure(reason));
    }
    for reason in ["rate_limited", "not_found", ""] {
        assert!(!is_real_failure(reason));
    }
}

#[test]
fn python_recorded_wins_and_failure_strikes() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("learned.json");
    let store = LearningStore::new(&path);
    let now = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
    let url = "https://User:Pass@Example.COM:443/path?x=1";
    let route = json!({"impersonate":"safari","phase":"curl"})
        .as_object()
        .expect("route object")
        .clone();

    store.record_success_at(url, "mobile", route.clone(), now);
    store.record_success_at(url, "mobile", route.clone(), now);
    assert_eq!(store.lookup_at(url, "mobile", now), Some(route));
    let data: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("saved store")).expect("store JSON");
    let entry = &data["user:pass@example.com:443::mobile"];
    assert_eq!(entry["wins"], 2);
    assert_eq!(entry["consecutive_fails"], 0);
    assert_eq!(entry["last_success"], "2026-12-05T00:00:00+00:00");

    store.record_failure_at(url, "mobile", false, now);
    let data: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("saved store")).expect("store JSON");
    assert_eq!(
        data["user:pass@example.com:443::mobile"]["consecutive_fails"],
        0
    );
    store.record_failure_at(url, "mobile", true, now);
    let data: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("saved store")).expect("store JSON");
    assert_eq!(
        data["user:pass@example.com:443::mobile"]["consecutive_fails"],
        1
    );
    store.record_failure_at(url, "mobile", true, now);
    assert_eq!(store.lookup_at(url, "mobile", now), None);
    assert_eq!(std::fs::read_to_string(path).expect("saved store"), "{}");
}

#[test]
fn python_recorded_ttl_and_lru() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("learned.json");
    std::fs::write(
        &path,
        r#"{
            "old::desktop":{"route":{"id":"old"},"last_used":"2026-11-04T00:00:00+00:00"},
            "recent::desktop":{"route":{"id":"recent"},"last_used":"2026-12-04T00:00:00+00:00"},
            "unknown::desktop":{"route":{"id":"unknown"},"last_used":"invalid"},
            "today::desktop":{"route":{"id":"today"},"last_used":"2026-12-05T00:00:00+00:00"}
        }"#,
    )
    .expect("seed store");
    let store = LearningStore::with_limits(&path, 30, 2);
    let now = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
    assert!(store.lookup_at("https://unknown", "desktop", now).is_some());
    assert!(store.lookup_at("https://today", "desktop", now).is_some());
    assert!(store.lookup_at("https://old", "desktop", now).is_none());
    assert!(store.lookup_at("https://recent", "desktop", now).is_none());
}

#[test]
fn new_route_resets_win_count_and_corrupt_store_is_ignored() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("learned.json");
    std::fs::write(&path, b"not JSON").expect("seed corrupt store");
    let store = LearningStore::new(&path);
    let now = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
    assert!(
        store
            .lookup_at("https://example.com", "auto", now)
            .is_none()
    );
    store.record_success_at(
        "https://example.com",
        "auto",
        json!({"phase":"curl"}).as_object().unwrap().clone(),
        now,
    );
    store.record_success_at(
        "https://example.com",
        "auto",
        json!({"phase":"browser"}).as_object().unwrap().clone(),
        now,
    );
    let data: Value =
        serde_json::from_slice(&std::fs::read(path).expect("saved store")).expect("store JSON");
    assert_eq!(data["example.com::desktop"]["wins"], 1);
    assert_eq!(data["example.com::desktop"]["route"]["phase"], "browser");
}

#[test]
fn timestamp_keeps_python_microsecond_width() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("learned.json");
    let store = LearningStore::new(&path);
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-05T00:00:00.123000+00:00")
        .expect("fixed timestamp")
        .with_timezone(&Utc);
    store.record_success_at(
        "https://example.com",
        "desktop",
        json!({"phase":"curl"}).as_object().unwrap().clone(),
        now,
    );
    let data: Value =
        serde_json::from_slice(&std::fs::read(path).expect("saved store")).expect("store JSON");
    assert_eq!(
        data["example.com::desktop"]["last_used"],
        "2026-12-05T00:00:00.123000+00:00"
    );
}
