use std::cell::RefCell;
use std::rc::Rc;

use decepticon_sandbox_web::planner::DeviceClass;
use decepticon_sandbox_web::reporting::FetchResult;
use decepticon_sandbox_web::search_envelope::{
    SearchFetchRequest, SearchOptions, SearchScope, search_envelope,
};
use serde_json::json;

fn result(ok: bool, content: &str, summary: &str) -> FetchResult {
    FetchResult {
        ok,
        content: content.to_owned(),
        final_url: String::new(),
        verdict: String::new(),
        profile_used: None,
        trace: Vec::new(),
        summary: summary.to_owned(),
        planned_attempts: 0,
        executed_attempts: 0,
        grid_exhausted: false,
        stop_reason: String::new(),
        untried_routes: Vec::new(),
        needs_agent_browser: false,
    }
}

fn options() -> SearchOptions {
    SearchOptions {
        timeout: 7,
        max_attempts: 3,
        enable_playwright: false,
    }
}

#[tokio::test]
async fn unknown_provider_is_rejected_before_fetch() {
    let calls = Rc::new(RefCell::new(0));
    let observed = calls.clone();
    let output = search_envelope("google", "hello", options(), move |_| {
        *observed.borrow_mut() += 1;
        async { result(false, "", "unexpected fetch") }
    })
    .await;

    assert_eq!(*calls.borrow(), 0);
    assert_eq!(output.exit_code, 1);
    assert_eq!(
        output.envelope,
        json!({
            "provider": "google",
            "query": "hello",
            "hits": [],
            "error": "provider 'google' not in allowlist ['duckduckgo']",
            "count": 0,
        })
    );
}

#[tokio::test]
async fn invalid_provider_error_uses_python_repr() {
    let output = search_envelope("foo'bar", "q", options(), |_| async {
        result(false, "", "unexpected fetch")
    })
    .await;
    assert_eq!(
        output.envelope["error"],
        "provider \"foo'bar\" not in allowlist ['duckduckgo']"
    );
}

#[tokio::test]
async fn invalid_provider_escapes_python_nonprintable_unicode() {
    for (provider, escaped) in [
        ("foo\u{2028}bar", "foo\\u2028bar"),
        ("foo\u{200b}bar", "foo\\u200bbar"),
        ("foo\u{a0}bar", "foo\\xa0bar"),
        ("foo\u{e0001}bar", "foo\\U000e0001bar"),
    ] {
        let output = search_envelope(provider, "q", options(), |_| async {
            result(false, "", "unexpected fetch")
        })
        .await;
        assert_eq!(
            output.envelope["error"],
            format!("provider '{escaped}' not in allowlist ['duckduckgo']")
        );
    }
}

#[tokio::test]
async fn successful_provider_fetch_parses_hits_and_passes_search_policy() {
    let seen = Rc::new(RefCell::new(None::<SearchFetchRequest>));
    let observed = seen.clone();
    let html = "<a class=\"result__a\" href=\"https://example.com/a\">Hit One</a><a class=\"result__snippet\" href=\"x\">snip</a>";
    let output = search_envelope("duckduckgo", "claude code", options(), move |request| {
        *observed.borrow_mut() = Some(request);
        async move { result(true, html, "") }
    })
    .await;

    assert_eq!(output.exit_code, 0);
    assert_eq!(
        *seen.borrow(),
        Some(SearchFetchRequest {
            url: "https://html.duckduckgo.com/html/?q=claude+code".to_owned(),
            device_class: DeviceClass::Desktop,
            scope: SearchScope::ProviderAllowlist,
            timeout: 7,
            max_attempts: 3,
            enable_playwright: false,
            enable_phase0: false,
        })
    );
    assert_eq!(
        output.envelope,
        json!({
            "provider": "duckduckgo",
            "query": "claude code",
            "hits": [{"title": "Hit One", "url": "https://example.com/a", "snippet": "snip"}],
            "error": null,
            "count": 1,
        })
    );
}

#[tokio::test]
async fn successful_fetch_with_no_hits_is_still_success() {
    let output = search_envelope("duckduckgo", "nothing", options(), |_| async {
        result(true, "<html></html>", "")
    })
    .await;
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.envelope["count"], 0);
    assert_eq!(output.envelope["hits"], json!([]));
    assert_eq!(output.envelope["error"], serde_json::Value::Null);
}

#[tokio::test]
async fn failed_provider_fetch_returns_summary_without_hits() {
    let output = search_envelope("duckduckgo", "x", options(), |_| async {
        result(false, "ignored", "all challenged")
    })
    .await;
    assert_eq!(output.exit_code, 1);
    assert_eq!(
        output.envelope,
        json!({
            "provider": "duckduckgo",
            "query": "x",
            "hits": [],
            "error": "provider fetch failed: all challenged",
            "count": 0,
        })
    );
}
