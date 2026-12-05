use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use decepticon_sandbox_web::planner::PriorityRoute;
use decepticon_sandbox_web::reporting::{Attempt, ReportProgress, ResponseUrl};
use decepticon_sandbox_web::scheduler::{
    CurlRequest, GridClient, GridOptions, GridOutcome, GridResponse, run_grid,
};
use decepticon_sandbox_web::waf_detector::ProfileCatalog;
use serde_json::{Value, json};

const PROFILES: &str = r#"
unknown_challenge:
  tls_impersonate_candidates: [[safari, chrome]]
  referer_strategies: [self_root]
  url_transform_order: [original, drop_www]
"#;
const MINIMAL_PROFILES: &str = r#"
unknown_challenge:
  tls_impersonate_candidates: [[safari]]
  referer_strategies: [self_root]
  url_transform_order: [original]
"#;

#[derive(Default)]
struct MockClient {
    responses: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<Value>>,
    warmups: Mutex<Vec<(String, String, Duration)>>,
}

impl GridClient for MockClient {
    fn request<'a>(
        &'a self,
        request: CurlRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<GridResponse>, String>> + Send + 'a>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(json!({
                "url": request.url,
                "impersonate": request.impersonate,
                "referer": request.referer,
            }));
            let kind = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("planned response");
            if kind == "ssrf" {
                return Err("ssrf_redirect_blocked: private address".to_owned());
            }
            if kind == "none" {
                return Err("no response".to_owned());
            }
            let (status, text) = match kind.as_str() {
                "ok" => (200, "{\"ok\":true}"),
                "suspect" => (200, "{}"),
                "rate" => (429, "limited"),
                "not_found" => (404, "missing"),
                "auth" => (401, "auth"),
                "blocked" => (500, "blocked"),
                _ => panic!("unexpected fixture response {kind}"),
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

    fn warmup<'a>(
        &'a self,
        url: &'a str,
        impersonate: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.warmups
                .lock()
                .unwrap()
                .push((url.to_owned(), impersonate.to_owned(), timeout));
        })
    }
}

#[tokio::test]
async fn python_source_grid_cases_match() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("fixtures/scheduler.json")).unwrap();
    for case in cases {
        let catalog = ProfileCatalog::from_yaml(if case["profile"] == "minimal" {
            MINIMAL_PROFILES
        } else {
            PROFILES
        });
        let name = case["name"].as_str().unwrap();
        let url = case["url"].as_str().unwrap();
        let mock = MockClient {
            responses: Mutex::new(
                case["responses"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value.as_str().unwrap().to_owned())
                    .collect(),
            ),
            ..MockClient::default()
        };
        let priority: Option<PriorityRoute> =
            serde_json::from_value(case["priority"].clone()).unwrap();
        let options = GridOptions {
            impersonate_first: case["impersonate_first"].as_str(),
            referer_strategy: case["referer_strategy"].as_str(),
            priority: priority.as_ref(),
            max_attempts: case["max_attempts"].as_u64().map(|value| value as usize),
            root_warmup: false,
            jitter_min: Duration::ZERO,
            jitter_max: Duration::ZERO,
            ..GridOptions::default()
        };
        let scope = case["scope"].as_str().unwrap();
        let check = |value: &str| match scope {
            "deny_all" => false,
            "original_only" => value == url,
            _ => true,
        };
        let outcome = run_grid(&mock, &catalog, url, &options, Some(&check))
            .await
            .unwrap();
        let result = outcome.result();
        let mut actual = result.to_dict();
        for row in actual["trace"].as_array_mut().unwrap() {
            row.as_object_mut().unwrap().remove("elapsed_s");
        }
        actual["content"] = json!(result.content);
        let mut expected = case["expected"].clone();
        if name == "ssrf_redirect" {
            assert_eq!(expected["needs_agent_browser"], true);
            expected["needs_agent_browser"] = json!(false);
            expected["untried_routes"] = json!([]);
        }
        assert_eq!(actual, expected, "source case {name}");
        assert_eq!(
            json!(&*mock.requests.lock().unwrap()),
            case["requests"],
            "requests in {name}"
        );
        assert!(
            mock.responses.lock().unwrap().is_empty(),
            "unused responses in {name}"
        );
        assert!(mock.warmups.lock().unwrap().is_empty());
        if matches!(
            name,
            "entry_refusal"
                | "probe_rate_limit"
                | "probe_not_found"
                | "probe_auth_required"
                | "grid_rate_limit"
                | "ssrf_redirect"
        ) {
            assert!(!outcome.browser_allowed, "browser eligibility in {name}");
        }
    }
}

#[tokio::test]
async fn root_warmup_uses_probe_identity_without_charging_grid_budget() {
    let mock = MockClient {
        responses: Mutex::new(["ok".to_owned()].into()),
        ..MockClient::default()
    };
    let catalog = ProfileCatalog::from_yaml(PROFILES);
    let options = GridOptions {
        timeout: Duration::from_secs(25),
        impersonate_first: Some("chrome"),
        max_attempts: Some(0),
        jitter_min: Duration::ZERO,
        jitter_max: Duration::ZERO,
        ..GridOptions::default()
    };
    let result = run_grid(
        &mock,
        &catalog,
        "HTTPS://WWW.Example.com:443/deep",
        &options,
        None,
    )
    .await
    .unwrap();
    assert_eq!(result.progress.executed_attempts, 1);
    assert_eq!(
        mock.warmups.lock().unwrap().as_slice(),
        &[(
            "HTTPS://WWW.Example.com:443/deep".to_owned(),
            "chrome".to_owned(),
            Duration::from_secs(15)
        )]
    );
    let warmup_url = mock.warmups.lock().unwrap()[0].0.clone();
    assert_eq!(url::Url::parse(&warmup_url).unwrap().path(), "/deep");
}

#[test]
fn safety_refusal_suppresses_r7_browser_hint_after_three_challenges() {
    let challenge = Attempt {
        phase: "grid".to_owned(),
        executor: "curl_cffi".to_owned(),
        url: "https://example.test/".to_owned(),
        url_transform: "original".to_owned(),
        impersonate: Some("safari".to_owned()),
        referer: "self_root".to_owned(),
        status: 403,
        body_size: 10,
        verdict: "challenge".to_owned(),
        reasons: Vec::new(),
        elapsed_s: 0.0,
        error: None,
    };
    let progress = ReportProgress {
        trace: vec![challenge.clone(); 3],
        profile_used: Some("cloudflare_turnstile".to_owned()),
        planned_attempts: 4,
        executed_attempts: 3,
        grid_exhausted: true,
        stop_reason: "exhausted".to_owned(),
        last: None,
        best_suspect: None,
    };
    let ordinary = GridOutcome {
        progress: progress.clone(),
        success: None,
        browser_allowed: true,
        scope_refused_url: None,
    };
    assert!(ordinary.result().summary.contains("browser_navigate"));
    for error in [
        "ssrf_redirect_blocked: private address",
        "roe_redirect_blocked: outside scope",
    ] {
        let mut refused = challenge.clone();
        refused.verdict = "unknown".to_owned();
        refused.error = Some(error.to_owned());
        let mut refused_progress = progress.clone();
        refused_progress.trace.push(refused);
        refused_progress.executed_attempts = 4;
        let outcome = GridOutcome {
            progress: refused_progress,
            success: None,
            browser_allowed: false,
            scope_refused_url: None,
        };
        let result = outcome.result();
        assert!(!result.summary.contains("browser_navigate"), "{error}");
        assert!(!result.needs_agent_browser, "{error}");
        assert!(result.untried_routes.is_empty(), "{error}");
    }
}
