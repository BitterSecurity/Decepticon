use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

mod support;

use decepticon_sandbox_web::fetch_tiers::{FetchTiersOutcome, run_phase0_then_grid};
use decepticon_sandbox_web::phase0::{
    HttpRequest, HttpResponse, Phase0Client, YtDlpError, YtDlpOutput, YtDlpRequest,
};
use decepticon_sandbox_web::reporting::ResponseUrl;
use decepticon_sandbox_web::safety::{DnsResolver, SafetyPolicy};
use decepticon_sandbox_web::scheduler::{CurlRequest, GridClient, GridOptions, GridResponse};
use decepticon_sandbox_web::waf_detector::ProfileCatalog;
use serde_json::{Value, json};

const PROFILES: &str = r#"
unknown_challenge:
  tls_impersonate_candidates: [[safari, chrome]]
  referer_strategies: [self_root]
  url_transform_order: [original, drop_www]
"#;

#[derive(Default)]
struct MockPhase0 {
    responses: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<Value>>,
}

impl Phase0Client for MockPhase0 {
    fn get<'a>(
        &'a self,
        request: HttpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(json!({
                "url": request.url,
                "impersonate": request.impersonate,
                "timeout": request.timeout.as_secs(),
            }));
            let value = self.responses.lock().unwrap().pop_front().unwrap();
            if let Some(error) = value["error"].as_str() {
                return Err(error.to_owned());
            }
            Ok(HttpResponse {
                status: value["status"].as_i64().unwrap(),
                text: value["text"].as_str().unwrap().to_owned(),
            })
        })
    }

    fn yt_dlp<'a>(
        &'a self,
        _: YtDlpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<YtDlpOutput, YtDlpError>> + Send + 'a>> {
        Box::pin(async { panic!("unexpected yt-dlp") })
    }
}

#[derive(Default)]
struct MockGrid {
    responses: Mutex<VecDeque<String>>,
    calls: Mutex<Vec<Value>>,
}

impl GridClient for MockGrid {
    fn request<'a>(
        &'a self,
        request: CurlRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<GridResponse>, String>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(json!({
                "url": request.url,
                "impersonate": request.impersonate,
                "referer": request.referer,
            }));
            let kind = self.responses.lock().unwrap().pop_front().unwrap();
            if kind == "ssrf" {
                return Err("ssrf_redirect_blocked: private address".to_owned());
            }
            let (status, text) = match kind.as_str() {
                "ok" => (200, "{\"ok\":true}"),
                "blocked" => (500, "blocked"),
                _ => panic!("unexpected grid response {kind}"),
            };
            Ok(Some(GridResponse {
                status,
                text: text.to_owned(),
                raw_content: Some(text.as_bytes().to_vec()),
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                cookies: Vec::new(),
                url: ResponseUrl::Text(request.url.to_owned()),
            }))
        })
    }
}

struct PublicDns;

impl DnsResolver for PublicDns {
    fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
        Ok(vec!["8.8.8.8".to_owned()])
    }
}

#[tokio::test]
async fn python_fetch_chain_cases_match() {
    if support::run_engagement_case_in_child_if_public("python_fetch_chain_cases_match") {
        return;
    }
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/fetch_tiers.json")).unwrap();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let url = case["url"].as_str().unwrap();
        let mut catalog = ProfileCatalog::from_yaml(PROFILES);
        catalog.load_warning = case["warning"].as_str().map(str::to_owned);
        let phase0 = MockPhase0 {
            responses: Mutex::new(case["phase0"].as_array().unwrap().iter().cloned().collect()),
            ..MockPhase0::default()
        };
        let grid = MockGrid {
            responses: Mutex::new(
                case["curl"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value.as_str().unwrap().to_owned())
                    .collect(),
            ),
            ..MockGrid::default()
        };
        let policy = SafetyPolicy::new(PublicDns, true, false);
        let options = GridOptions {
            referer_strategy: case["referer_strategy"].as_str(),
            max_attempts: case["max_attempts"].as_u64().map(|n| n as usize),
            root_warmup: false,
            jitter_min: Duration::ZERO,
            jitter_max: Duration::ZERO,
            ..GridOptions::default()
        };
        let check = |_: &str| case["scope"] != "deny";
        let outcome = run_phase0_then_grid(
            &phase0,
            &grid,
            &catalog,
            &policy,
            url,
            &options,
            Some(&check),
        )
        .await
        .unwrap();
        let result = outcome.result();
        let mut actual = result.to_dict();
        for attempt in actual["trace"].as_array_mut().unwrap() {
            attempt.as_object_mut().unwrap().remove("elapsed_s");
        }
        actual["content"] = json!(result.content);
        assert_eq!(actual, case["expected"], "result in {name}");
        assert_eq!(
            json!(*phase0.calls.lock().unwrap()),
            case["phase0_calls"],
            "phase0 calls in {name}"
        );
        assert_eq!(
            json!(*grid.calls.lock().unwrap()),
            case["curl_calls"],
            "grid calls in {name}"
        );
        assert!(
            phase0.responses.lock().unwrap().is_empty(),
            "unused phase0 responses in {name}"
        );
        assert!(
            grid.responses.lock().unwrap().is_empty(),
            "unused grid responses in {name}"
        );
        assert_eq!(
            matches!(outcome, FetchTiersOutcome::Phase0(_)),
            name == "phase0_success" || name == "warning_then_success"
        );
    }
}

#[tokio::test]
async fn first_scope_refusal_is_final_even_if_predicate_changes() {
    if support::run_engagement_case_in_child_if_public(
        "first_scope_refusal_is_final_even_if_predicate_changes",
    ) {
        return;
    }
    let checks = AtomicUsize::new(0);
    let check = |_: &str| checks.fetch_add(1, Ordering::Relaxed) > 0;
    let phase0 = MockPhase0::default();
    let grid = MockGrid::default();
    let outcome = run_phase0_then_grid(
        &phase0,
        &grid,
        &ProfileCatalog::from_yaml(PROFILES),
        &SafetyPolicy::new(PublicDns, true, false),
        "https://reddit.com/r/rust",
        &GridOptions::default(),
        Some(&check),
    )
    .await
    .unwrap();
    assert_eq!(outcome.result().stop_reason, "roe_refused");
    assert_eq!(checks.load(Ordering::Relaxed), 1);
    assert!(phase0.calls.lock().unwrap().is_empty());
    assert!(grid.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn safety_refusal_after_phase0_failure_suppresses_browser_guidance() {
    if support::run_engagement_case_in_child_if_public(
        "safety_refusal_after_phase0_failure_suppresses_browser_guidance",
    ) {
        return;
    }
    let phase0 = MockPhase0 {
        responses: Mutex::new(
            [
                json!({"status": 403, "text": "denied"}),
                json!({"status": 403, "text": "denied"}),
            ]
            .into(),
        ),
        ..MockPhase0::default()
    };
    let grid = MockGrid {
        responses: Mutex::new(["ssrf".to_owned()].into()),
        ..MockGrid::default()
    };
    let options = GridOptions {
        max_attempts: Some(1),
        root_warmup: false,
        ..GridOptions::default()
    };
    let outcome = run_phase0_then_grid(
        &phase0,
        &grid,
        &ProfileCatalog::from_yaml(PROFILES),
        &SafetyPolicy::new(PublicDns, true, false),
        "https://reddit.com/r/rust",
        &options,
        None,
    )
    .await
    .unwrap();
    let result = outcome.result();
    assert!(!result.needs_agent_browser);
    assert!(result.untried_routes.is_empty());
    assert!(!outcome.browser_allowed());
    assert_eq!(result.trace.len(), 3);
}

#[tokio::test]
async fn phase0_refusal_remains_in_trace_and_suppresses_browser_guidance() {
    if support::run_engagement_case_in_child_if_public(
        "phase0_refusal_remains_in_trace_and_suppresses_browser_guidance",
    ) {
        return;
    }
    for refusal in [
        "roe_redirect_blocked:https://outside.invalid/",
        "ssrf_redirect_blocked:private address",
        "_PhaseBlocked",
    ] {
        let phase0 = MockPhase0 {
            responses: Mutex::new([json!({"error": refusal}), json!({"error": refusal})].into()),
            ..MockPhase0::default()
        };
        let grid = MockGrid {
            responses: Mutex::new(["blocked".to_owned()].into()),
            ..MockGrid::default()
        };
        let options = GridOptions {
            max_attempts: Some(1),
            root_warmup: false,
            jitter_min: Duration::ZERO,
            jitter_max: Duration::ZERO,
            ..GridOptions::default()
        };
        let outcome = run_phase0_then_grid(
            &phase0,
            &grid,
            &ProfileCatalog::from_yaml(PROFILES),
            &SafetyPolicy::new(PublicDns, true, false),
            "https://reddit.com/r/rust",
            &options,
            None,
        )
        .await
        .unwrap();
        let result = outcome.result();
        assert_eq!(result.trace[0].error.as_deref(), Some(refusal));
        assert_eq!(result.trace[1].error.as_deref(), Some(refusal));
        assert!(!result.needs_agent_browser);
        assert!(result.untried_routes.is_empty());
        assert!(!outcome.browser_allowed());
        assert_eq!(grid.calls.lock().unwrap().len(), 1);
    }
}
