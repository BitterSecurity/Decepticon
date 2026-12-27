//! Browser fallback: runs the Node templates, checks where the page ended up
//! and hands browser-cleared cookies to the HTTP session pool.
//!
//! The `fetch` command does not call this module; the public-web image has no
//! Node or Chrome, and a public-web session refuses the browser anyway.

mod envelope;
mod node;
#[cfg(all(test, unix))]
mod tests;

use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::planner::DeviceClass;
use crate::reporting::Attempt;
use crate::safety::{DnsResolver, SafetyPolicy, public_web_session};
use crate::scheduler::verdict_name;
use crate::session_pool::{SessionPool, pool_enabled};
use crate::url_parts::{UrlParts, UrlPartsError, normalized_urlsplit_input};
use crate::validators::{ResponseView, ValidationOptions, Verdict, validate};
use crate::waf_detector::ProfileCatalog;

use envelope::Envelope;
pub use node::BrowserHost;

const REAL_CHROME: &str = "playwright_real_chrome";
const MOBILE_CHROME: &str = "playwright_mobile_chrome";

pub struct BrowserRequest<'a> {
    pub url: &'a str,
    pub profile_id: &'a str,
    pub success_selectors: &'a [&'a str],
    pub device_class: DeviceClass,
    /// Seconds for the page; the Node process gets ten more.
    pub timeout: u64,
    pub profile_dir: Option<PathBuf>,
    /// An executor from the profile's `fallback_when_challenge` list.
    pub force_executor: Option<&'a str>,
}

/// What the caller already holds for the HTTP routes.
pub struct BrowserContext<'a, R> {
    pub host: &'a BrowserHost,
    pub policy: &'a SafetyPolicy<R>,
    pub catalog: &'a ProfileCatalog,
    pub scope_check: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
    pub pool: Option<&'a SessionPool>,
}

/// Runs the matching template and returns the attempt with the page's HTML.
/// The HTML is empty whenever the final URL was refused. An error is the text
/// Python's exception would leave in the fallback attempt.
pub async fn run_playwright_fallback<R: DnsResolver>(
    context: &BrowserContext<'_, R>,
    request: &BrowserRequest<'_>,
) -> Result<(Attempt, String), String> {
    let choice = choose(context.catalog, request);
    let started = Instant::now();
    let mut attempt = new_attempt(request.url, &choice);
    if context.policy.is_public_web() || public_web_session() {
        attempt.verdict = verdict_name(Verdict::Blocked).to_owned();
        attempt.error = Some("ssrf_blocked:public_web_browser_unavailable".to_owned());
        return Ok((attempt, String::new()));
    }
    let node = context.host.node();
    let template = match (&node, choice.as_str()) {
        (None, _) => Err("node/npx not available for local Playwright template".to_owned()),
        (Some(_), REAL_CHROME) => Ok("playwright_real_chrome.js"),
        (Some(_), MOBILE_CHROME) => Ok("playwright_mobile_chrome.js"),
        (Some(_), other) => Err(format!("no template for executor {other}")),
    };
    let (node, template) = match (node, template) {
        (Some(node), Ok(template)) => (node, template),
        (_, template) => {
            attempt.error = template.err();
            attempt.elapsed_s = elapsed(started);
            return Ok((attempt, String::new()));
        }
    };
    let input = template_input(context, request, &choice)?;
    let run = context
        .host
        .run(&node, template, &input, request.timeout.saturating_add(10))
        .await;
    attempt.elapsed_s = elapsed(started);
    if run.code != 0 || run.stdout.is_empty() {
        let message = if run.stderr.is_empty() {
            "no stdout"
        } else {
            &run.stderr
        };
        attempt.error = Some(message.chars().take(300).collect());
        return Ok((attempt, String::new()));
    }
    Ok(judge(
        context,
        request,
        attempt,
        envelope::parse(&run.stdout, request.url),
    ))
}

fn new_attempt(url: &str, executor: &str) -> Attempt {
    Attempt {
        phase: "fallback".to_owned(),
        executor: executor.to_owned(),
        url: url.to_owned(),
        url_transform: "original".to_owned(),
        impersonate: None,
        referer: String::new(),
        status: 0,
        body_size: 0,
        verdict: verdict_name(Verdict::Unknown).to_owned(),
        reasons: Vec::new(),
        elapsed_s: 0.0,
        error: None,
    }
}

fn elapsed(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
}

/// A profile may still name the legacy `playwright_mcp` executors; the sandbox
/// has only the local templates.
fn choose(catalog: &ProfileCatalog, request: &BrowserRequest<'_>) -> String {
    let choice = match request.force_executor.filter(|name| !name.is_empty()) {
        Some(name) => name,
        None => {
            let capabilities = catalog
                .profile(request.profile_id)
                .map_or(&[][..], |profile| &profile.capabilities_needed);
            pick_executor(capabilities, request.device_class)
        }
    };
    if !choice.starts_with("playwright_mcp") {
        choice.to_owned()
    } else if choice.contains("mobile") {
        MOBILE_CHROME.to_owned()
    } else {
        REAL_CHROME.to_owned()
    }
}

fn pick_executor(capabilities: &[String], device_class: DeviceClass) -> &'static str {
    if device_class == DeviceClass::Mobile
        || capabilities
            .iter()
            .any(|name| name == "needs_mobile_context")
    {
        MOBILE_CHROME
    } else {
        REAL_CHROME
    }
}

fn template_input<R: DnsResolver>(
    context: &BrowserContext<'_, R>,
    request: &BrowserRequest<'_>,
    choice: &str,
) -> Result<Value, String> {
    let profile_dir = match &request.profile_dir {
        Some(directory) => directory.clone(),
        None => context
            .host
            .profile_dir(&url_host(request.url)?, choice.contains("mobile")),
    };
    let mut input = Map::new();
    input.insert("url".into(), json!(request.url));
    input.insert("profileDir".into(), json!(profile_dir.to_string_lossy()));
    input.insert(
        "timeout".into(),
        json!(request.timeout.saturating_mul(1000)),
    );
    input.insert("headless".into(), json!(context.host.headless));
    input.insert(
        "allowPrivate".into(),
        json!(context.policy.allows_private()),
    );
    if choice == MOBILE_CHROME {
        input.insert("device".into(), json!("iPhone 13 Pro"));
    }
    if let Some(selector) = request.success_selectors.first() {
        input.insert("waitSelector".into(), json!(selector));
    }
    Ok(Value::Object(input))
}

/// `(urlsplit(url).hostname or "unknown").lower()`
fn url_host(url: &str) -> Result<String, String> {
    let normalized = normalized_urlsplit_input(url);
    let Some(parts) = UrlParts::split(&normalized) else {
        return Ok("unknown".to_owned());
    };
    match parts.validate() {
        Ok(()) | Err(UrlPartsError::InvalidPort(_)) => {}
        Err(error) => return Err(format!("ValueError:{error}")),
    }
    let host = parts.hostname();
    Ok(if host.is_empty() {
        "unknown".to_owned()
    } else {
        host
    })
}

/// The browser follows redirects itself, so its final URL gets the same
/// address and scope checks as every HTTP hop before any content is returned.
fn judge<R: DnsResolver>(
    context: &BrowserContext<'_, R>,
    request: &BrowserRequest<'_>,
    mut attempt: Attempt,
    page: Envelope,
) -> (Attempt, String) {
    attempt.status = page.status;
    attempt.body_size = page.html.chars().count();
    attempt.url.clone_from(&page.final_url);
    let (allowed, reason) = context.policy.classify_url(&page.final_url);
    if !allowed {
        let refusal = format!("ssrf_blocked:{reason}");
        return (blocked(attempt, &refusal, &refusal), String::new());
    }
    if context
        .scope_check
        .is_some_and(|in_scope| !in_scope(&page.final_url))
    {
        let error = "ROE_REFUSED: final URL not in engagement scope";
        return (blocked(attempt, "roe_out_of_scope", error), String::new());
    }
    let result = validate(
        &ResponseView::new(page.status, &page.html),
        &ValidationOptions {
            success_selectors: request.success_selectors,
            ..ValidationOptions::default()
        },
    );
    attempt.verdict = verdict_name(result.verdict).to_owned();
    if result.ok() && !page.cookies.is_empty() {
        bridge_cookies(context.pool, request.url, &page);
    }
    attempt.reasons = result.reasons;
    if let Some(automation) = &page.automation {
        attempt.reasons.push(format!("automation:{automation}"));
    }
    (attempt, page.html)
}

fn blocked(mut attempt: Attempt, reason: &str, error: &str) -> Attempt {
    attempt.verdict = verdict_name(Verdict::Blocked).to_owned();
    attempt.reasons = vec![reason.to_owned()];
    attempt.error = Some(error.to_owned());
    attempt
}

/// The browser is a real Chrome, so its cookies seed the "chrome" identity of
/// the requested host. Python ignores a failure here and so does the caller's
/// result; it is only written to stderr.
fn bridge_cookies(pool: Option<&SessionPool>, url: &str, page: &Envelope) {
    let Some(pool) = pool.filter(|_| pool_enabled()) else {
        return;
    };
    if let Err(error) = pool.inject_cookies(
        url,
        &page.final_url,
        "chrome",
        &page.cookies,
        page.user_agent.as_deref(),
    ) {
        eprintln!("browser cookies were not reused: {error}");
    }
}
