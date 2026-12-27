//! Curl probe and diversity-grid scheduling for one web fetch.
//!
//! The client callback owns HTTP, session reuse, redirects and per-hop safety.
//! This module owns the order, verdicts, trace and attempt budget.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use crate::planner::{Candidate, DeviceClass, PriorityRoute, build_plan};
use crate::reporting::{
    Attempt, FetchResult, ObservedResponse, ReportProgress, ResponseSnapshot, ResponseUrl,
    build_result, give_up, safety_refusal,
};
use crate::url_parts::{UrlParts, normalized_urlsplit_input, split_scheme};
use crate::url_transforms::TransformError;
use crate::validators::{self, ValidationOptions, Verdict};
use crate::waf_detector::{self, DetectionHit, ProfileCatalog};

/// Owned data needed by validation, detection and reporting.
#[derive(Debug, Clone)]
pub struct GridResponse {
    pub status: i64,
    pub text: String,
    pub raw_content: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub cookies: Vec<(String, String)>,
    pub url: ResponseUrl,
}

impl GridResponse {
    fn snapshot(&self) -> ResponseSnapshot {
        ResponseSnapshot {
            text: Some(self.text.clone()),
            url: self.url.clone(),
        }
    }
}

/// The referer is the resolved HTTP header value, not the strategy name.
pub struct CurlRequest<'a> {
    pub url: &'a str,
    pub impersonate: &'a str,
    pub referer: &'a str,
    pub timeout: Duration,
}

/// An adapter can delegate these methods to `SessionPool::request`/`warmup`.
/// `warmup` receives the original URL, which `SessionPool` reduces to the root.
/// It must preserve redirect scope and SSRF checks on every hop. Errors with
/// `ssrf_redirect_blocked:`, `roe_redirect_blocked:`, `ssrf_blocked:` or
/// `roe_out_of_scope:` suppress browser retry.
pub trait GridClient {
    fn request<'a>(
        &'a self,
        request: CurlRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<GridResponse>, String>> + Send + 'a>>;

    fn warmup<'a>(
        &'a self,
        _url: &'a str,
        _impersonate: &'a str,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

pub struct GridOptions<'a> {
    pub device_class: DeviceClass,
    pub impersonate_first: Option<&'a str>,
    pub referer_strategy: Option<&'a str>,
    pub priority: Option<&'a PriorityRoute>,
    pub success_selectors: &'a [&'a str],
    pub timeout: Duration,
    pub max_attempts: Option<usize>,
    pub root_warmup: bool,
    pub jitter_min: Duration,
    pub jitter_max: Duration,
}

impl Default for GridOptions<'_> {
    fn default() -> Self {
        Self {
            device_class: DeviceClass::Auto,
            impersonate_first: None,
            referer_strategy: None,
            priority: None,
            success_selectors: &[],
            timeout: Duration::from_secs(25),
            max_attempts: None,
            root_warmup: true,
            jitter_min: Duration::from_millis(150),
            jitter_max: Duration::from_millis(400),
        }
    }
}

/// Retains progress so a later browser wrapper can append fallback attempts.
pub struct GridOutcome {
    pub progress: ReportProgress,
    pub success: Option<ObservedResponse>,
    pub browser_allowed: bool,
    pub scope_refused_url: Option<String>,
}

pub(crate) fn profile_warning(catalog: &ProfileCatalog, url: &str) -> Option<Attempt> {
    catalog.load_warning.as_ref().map(|warning| Attempt {
        phase: "probe".to_owned(),
        executor: "profile_loader".to_owned(),
        url: url.to_owned(),
        url_transform: "original".to_owned(),
        impersonate: None,
        referer: String::new(),
        status: 0,
        body_size: 0,
        verdict: "unknown".to_owned(),
        reasons: Vec::new(),
        elapsed_s: 0.0,
        error: Some(format!("profiles_fallback: {warning}")),
    })
}

pub(crate) fn entry_refused(catalog: &ProfileCatalog, url: &str) -> GridOutcome {
    let mut trace = Vec::new();
    if let Some(warning) = profile_warning(catalog, url) {
        trace.push(warning);
    }
    trace.push(scope_skip(url, "original", "probe"));
    GridOutcome {
        progress: ReportProgress {
            trace,
            profile_used: None,
            planned_attempts: 0,
            executed_attempts: 0,
            grid_exhausted: false,
            stop_reason: "roe_refused".to_owned(),
            last: None,
            best_suspect: None,
        },
        success: None,
        browser_allowed: false,
        scope_refused_url: Some(url.to_owned()),
    }
}

impl GridOutcome {
    pub fn result(&self) -> FetchResult {
        if let Some(url) = &self.scope_refused_url {
            return FetchResult {
                ok: false,
                content: String::new(),
                final_url: url.clone(),
                verdict: "blocked".to_owned(),
                profile_used: None,
                trace: self.progress.trace.clone(),
                summary: "ROE_REFUSED: target host not in engagement scope".to_owned(),
                planned_attempts: 0,
                executed_attempts: 0,
                grid_exhausted: false,
                stop_reason: "roe_refused".to_owned(),
                untried_routes: Vec::new(),
                needs_agent_browser: false,
            };
        }
        match &self.success {
            Some(success) => build_result(success, self.progress.clone()),
            None => {
                let mut result = give_up(self.progress.clone());
                if safety_refusal(&result.trace) {
                    result.untried_routes.clear();
                    result.needs_agent_browser = false;
                }
                result
            }
        }
    }
}

fn scope_skip(url: &str, transform: &str, phase: &str) -> Attempt {
    Attempt {
        phase: phase.to_owned(),
        executor: "scope_gate".to_owned(),
        url: url.to_owned(),
        url_transform: transform.to_owned(),
        impersonate: None,
        referer: String::new(),
        status: 0,
        body_size: 0,
        verdict: "blocked".to_owned(),
        reasons: vec!["roe_out_of_scope".to_owned()],
        elapsed_s: 0.0,
        error: Some("ROE_REFUSED: host not in engagement scope".to_owned()),
    }
}

fn root_of(url: &str) -> String {
    let normalized = normalized_urlsplit_input(url);
    let (scheme, _) = split_scheme(&normalized);
    let authority = UrlParts::split(&normalized)
        .map(|parts| parts.authority().to_owned())
        .unwrap_or_default();
    format!(
        "{}://{authority}/",
        scheme.unwrap_or("").to_ascii_lowercase()
    )
}

fn referer_url(url: &str, strategy: &str) -> String {
    match strategy {
        "google_search" => "https://www.google.com/".to_owned(),
        "self_root" => root_of(url),
        _ => String::new(),
    }
}

async fn run_attempt<C: GridClient>(
    client: &C,
    route: &Candidate,
    phase: &str,
    timeout: Duration,
    selectors: &[&str],
) -> (Attempt, Option<GridResponse>) {
    let header_referer = referer_url(&route.url, &route.referer);
    let start = Instant::now();
    let received = client
        .request(CurlRequest {
            url: &route.url,
            impersonate: &route.impersonate,
            referer: &header_referer,
            timeout,
        })
        .await;
    let mut attempt = Attempt {
        phase: phase.to_owned(),
        executor: "curl_cffi".to_owned(),
        url: route.url.clone(),
        url_transform: route.transform.clone(),
        impersonate: Some(route.impersonate.clone()),
        referer: route.referer.clone(),
        status: 0,
        body_size: 0,
        verdict: String::new(),
        reasons: Vec::new(),
        elapsed_s: (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
        error: None,
    };
    let response = match received {
        Ok(Some(response)) => response,
        Ok(None) => {
            attempt.error = Some("no response".to_owned());
            attempt.verdict = "unknown".to_owned();
            return (attempt, None);
        }
        Err(error) => {
            attempt.error = Some(error);
            attempt.verdict = "unknown".to_owned();
            return (attempt, None);
        }
    };
    let headers: Vec<_> = response
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let cookies: Vec<_> = response
        .cookies
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let verdict = validators::validate(
        &validators::ResponseView {
            status: response.status,
            text: &response.text,
            raw_content: response.raw_content.as_deref(),
            headers: &headers,
            cookies: &cookies,
        },
        &ValidationOptions {
            success_selectors: selectors,
            known_bad_sizes: route.known_bad_sizes.as_deref().unwrap_or(&[]),
            ..ValidationOptions::default()
        },
    );
    attempt.status = verdict.status;
    attempt.body_size = verdict.body_size;
    attempt.verdict = verdict_name(verdict.verdict).to_owned();
    attempt.reasons = verdict.reasons;
    (attempt, Some(response))
}

pub(crate) fn verdict_name(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::StrongOk => "strong_ok",
        Verdict::WeakOk => "weak_ok",
        Verdict::SuspectOk => "suspect_ok",
        Verdict::Challenge => "challenge",
        Verdict::Blocked => "blocked",
        Verdict::RateLimited => "rate_limited",
        Verdict::AuthRequired => "auth_required",
        Verdict::NotFound => "not_found",
        Verdict::Unknown => "unknown",
    }
}

fn is_ok(verdict: &str) -> bool {
    matches!(verdict, "strong_ok" | "weak_ok")
}

fn is_terminal(verdict: &str) -> bool {
    matches!(verdict, "rate_limited" | "auth_required" | "not_found")
}

fn observation(attempt: &Attempt, response: &GridResponse) -> ObservedResponse {
    ObservedResponse {
        response: Some(response.snapshot()),
        attempt: attempt.clone(),
    }
}

async fn jitter(min: Duration, max: Duration) {
    let lower = min.as_millis().min(u64::MAX as u128) as u64;
    let upper = max.as_millis().min(u64::MAX as u128) as u64;
    let millis = if upper > lower {
        fastrand::u64(lower..=upper)
    } else {
        lower
    };
    if millis > 0 {
        tokio::time::sleep(Duration::from_millis(millis)).await;
    }
}

/// Run one probe, then detect and execute the bounded or exhaustive curl plan.
pub async fn run_grid<C: GridClient>(
    client: &C,
    catalog: &ProfileCatalog,
    url: &str,
    options: &GridOptions<'_>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
) -> Result<GridOutcome, TransformError> {
    if scope_check.is_some_and(|check| !check(url)) {
        return Ok(entry_refused(catalog, url));
    }
    let mut progress = ReportProgress {
        trace: Vec::new(),
        profile_used: None,
        planned_attempts: 0,
        executed_attempts: 0,
        grid_exhausted: false,
        stop_reason: String::new(),
        last: None,
        best_suspect: None,
    };
    if let Some(warning) = profile_warning(catalog, url) {
        progress.trace.push(warning);
    }

    let impersonate = options
        .impersonate_first
        .filter(|s| !s.is_empty())
        .unwrap_or(if options.device_class == DeviceClass::Mobile {
            "safari_ios"
        } else {
            "safari"
        });
    let referer = options
        .referer_strategy
        .filter(|s| !s.is_empty())
        .unwrap_or("self_root");
    if options.root_warmup {
        let root = root_of(url);
        if root != url {
            client
                .warmup(
                    url,
                    impersonate,
                    options.timeout.min(Duration::from_secs(15)),
                )
                .await;
        }
    }

    let probe_route = Candidate {
        profile_id: String::new(),
        transform: "original".to_owned(),
        url: url.to_owned(),
        impersonate: impersonate.to_owned(),
        referer: referer.to_owned(),
        known_bad_sizes: None,
    };
    let (probe, response) = run_attempt(
        client,
        &probe_route,
        "probe",
        options.timeout,
        options.success_selectors,
    )
    .await;
    progress.trace.push(probe.clone());
    progress.executed_attempts = 1;
    let mut probe_response = None;
    if let Some(response) = response {
        let observed = observation(&probe, &response);
        progress.last = Some(observed.clone());
        if is_ok(&probe.verdict) {
            progress.stop_reason = "success".to_owned();
            return Ok(GridOutcome {
                progress,
                success: Some(observed),
                browser_allowed: false,
                scope_refused_url: None,
            });
        }
        if probe.verdict == "suspect_ok" {
            progress.best_suspect = Some(observed);
        } else if is_terminal(&probe.verdict) {
            progress.stop_reason = probe.verdict;
            return Ok(GridOutcome {
                progress,
                success: None,
                browser_allowed: false,
                scope_refused_url: None,
            });
        }
        probe_response = Some(response);
    }
    let hits = if let Some(response) = &probe_response {
        let headers: Vec<_> = response
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let cookies: Vec<_> = response
            .cookies
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        catalog.detect(
            &waf_detector::ResponseView {
                text: &response.text,
                headers: &headers,
                cookies: &cookies,
            },
            0.0,
        )
    } else {
        vec![DetectionHit {
            profile_id: "unknown_challenge".to_owned(),
            confidence: 0.1,
            signals: vec!["no_probe_response".to_owned()],
        }]
    };
    progress.profile_used = hits.first().map(|hit| hit.profile_id.clone());
    let plan = build_plan(
        url,
        &hits,
        catalog,
        options.device_class,
        impersonate,
        referer,
        options.priority,
    )?;
    progress.planned_attempts = plan.len();
    let mut success = None;
    let mut completed = true;
    for candidate in plan {
        if options
            .max_attempts
            .is_some_and(|budget| progress.executed_attempts >= budget)
        {
            progress.stop_reason = "budget".to_owned();
            completed = false;
            break;
        }
        if scope_check.is_some_and(|check| !check(&candidate.url)) {
            progress
                .trace
                .push(scope_skip(&candidate.url, &candidate.transform, "grid"));
            continue;
        }
        let (attempt, response) = run_attempt(
            client,
            &candidate,
            "grid",
            options.timeout,
            options.success_selectors,
        )
        .await;
        progress.trace.push(attempt.clone());
        progress.executed_attempts += 1;
        if let Some(response) = response {
            let observed = observation(&attempt, &response);
            progress.last = Some(observed.clone());
            if is_ok(&attempt.verdict) {
                progress.profile_used = Some(candidate.profile_id);
                progress.stop_reason = "success".to_owned();
                success = Some(observed);
                completed = false;
                break;
            }
            if attempt.verdict == "suspect_ok" && progress.best_suspect.is_none() {
                progress.best_suspect = Some(observed);
            }
            if is_terminal(&attempt.verdict) {
                progress.stop_reason = attempt.verdict;
                completed = false;
                break;
            }
        }
        jitter(options.jitter_min, options.jitter_max).await;
    }
    if completed {
        progress.grid_exhausted = true;
        progress.stop_reason = "exhausted".to_owned();
    }
    let safety_blocked = safety_refusal(&progress.trace);
    let browser_allowed =
        success.is_none() && !is_terminal(&progress.stop_reason) && !safety_blocked;
    Ok(GridOutcome {
        progress,
        success,
        browser_allowed,
        scope_refused_url: None,
    })
}
