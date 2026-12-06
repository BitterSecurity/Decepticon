//! Official public-endpoint routes tried before the generic curl grid.
//!
//! `pooled_phase0` adapts HTTP requests and guarded yt-dlp execution.
//! This module owns platform selection, route order, attempt records and gates.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::safety::{DnsResolver, SafetyPolicy, public_web_session};
use crate::url_parts::{UrlParts, normalized_urlsplit_input};
use crate::validators::parse_python_json;

const PHASE0_HEADERS: [(&str, &str); 2] = [
    (
        "Accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
    ("Accept-Language", "en-US,en;q=0.9,ko;q=0.8"),
];

pub struct HttpRequest<'a> {
    pub url: &'a str,
    pub impersonate: &'static str,
    pub timeout: Duration,
    pub headers: &'static [(&'static str, &'static str)],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: i64,
    pub text: String,
}

pub struct YtDlpRequest<'a> {
    pub url: &'a str,
    pub timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtDlpOutput {
    pub return_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YtDlpError {
    MissingBinary,
    Exception(String),
}

/// HTTP adapters must check every redirect hop against RoE and SSRF.
/// The pooled yt-dlp adapter checks the managed-session marker; its caller must
/// provide an actual OpenShell network policy for subprocess redirects.
/// Implementations return a diagnostic string for HTTP errors.
pub trait Phase0Client {
    /// Public-web requests must use checked DNS addresses or fail before networking.
    fn public_web_dns_guarded(&self) -> bool {
        false
    }

    fn get<'a>(
        &'a self,
        request: HttpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>>;

    fn yt_dlp<'a>(
        &'a self,
        request: YtDlpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<YtDlpOutput, YtDlpError>> + Send + 'a>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase0Attempt {
    pub platform: String,
    pub route: String,
    pub ok: bool,
    pub status: i64,
    pub bytes: usize,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase0Result {
    pub platform: String,
    pub ok: bool,
    pub route: Option<String>,
    pub content: String,
    pub final_url: String,
    pub attempts: Vec<Phase0Attempt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Reddit,
    X,
    Youtube,
    Github,
    Npm,
    Pypi,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Reddit => "reddit",
            Self::X => "x",
            Self::Youtube => "youtube",
            Self::Github => "github",
            Self::Npm => "npm",
            Self::Pypi => "pypi",
        }
    }
}

fn parts(url: &str) -> Result<Option<(String, String)>, String> {
    let normalized = normalized_urlsplit_input(url);
    let Some(parts) = UrlParts::split(&normalized) else {
        return Ok(None);
    };
    parts
        .validate()
        .map_err(|error| format!("ValueError:{error}"))?;
    Ok(Some((parts.hostname(), parts.path().to_owned())))
}

fn detect(mut host: String) -> Option<Platform> {
    if let Some(stripped) = host.strip_prefix("www.") {
        host = stripped.to_owned();
    }
    match host.as_str() {
        "reddit.com" | "redd.it" => Some(Platform::Reddit),
        "x.com" | "twitter.com" => Some(Platform::X),
        "youtube.com" | "youtu.be" => Some(Platform::Youtube),
        "github.com" => Some(Platform::Github),
        "npmjs.com" => Some(Platform::Npm),
        "pypi.org" => Some(Platform::Pypi),
        _ if host.ends_with(".reddit.com") => Some(Platform::Reddit),
        _ if host.ends_with(".x.com") || host.ends_with(".twitter.com") => Some(Platform::X),
        _ if host.ends_with(".youtube.com") => Some(Platform::Youtube),
        _ => None,
    }
}

fn attempt(
    platform: Platform,
    route: &str,
    ok: bool,
    status: i64,
    body: &str,
    note: &str,
) -> Phase0Attempt {
    Phase0Attempt {
        platform: platform.name().to_owned(),
        route: route.to_owned(),
        ok,
        status,
        bytes: body.chars().count(),
        note: note.to_owned(),
    }
}

fn failed(platform: Platform, url: &str, attempts: Vec<Phase0Attempt>) -> Phase0Result {
    Phase0Result {
        platform: platform.name().to_owned(),
        ok: false,
        route: None,
        content: String::new(),
        final_url: url.to_owned(),
        attempts,
    }
}

fn won(
    platform: Platform,
    route: &str,
    url: &str,
    content: String,
    attempts: Vec<Phase0Attempt>,
) -> Phase0Result {
    Phase0Result {
        platform: platform.name().to_owned(),
        ok: true,
        route: Some(route.to_owned()),
        content,
        final_url: url.to_owned(),
        attempts,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
        Some(Value::Bool(true)) => true,
    }
}

fn json_field(response: &HttpResponse, field: &str) -> Result<bool, &'static str> {
    if response.status != 200 {
        return Ok(false);
    }
    let parsed = parse_python_json(&response.text).ok_or("JSONDecodeError")?;
    let Value::Object(fields) = parsed else {
        return Err("AttributeError");
    };
    Ok(truthy(fields.get(field)))
}

struct Gate<'a, C, R> {
    client: &'a C,
    policy: &'a SafetyPolicy<R>,
    scope_check: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
    timeout: Duration,
}

fn check_target<R: DnsResolver>(
    policy: &SafetyPolicy<R>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    url: &str,
) -> Result<(), String> {
    if scope_check.is_some_and(|check| !check(url)) {
        return Err(format!("roe_out_of_scope:{url}"));
    }
    let (allowed, reason) = policy.classify_url(url);
    if !allowed {
        return Err(format!("ssrf_blocked:{reason}"));
    }
    Ok(())
}

impl<C: Phase0Client, R: DnsResolver + Sync> Gate<'_, C, R> {
    fn check(&self, url: &str) -> Result<(), String> {
        check_target(self.policy, self.scope_check, url)
    }

    async fn get(&self, url: &str) -> Result<HttpResponse, String> {
        self.check(url).map_err(|_| "_PhaseBlocked".to_owned())?;
        if (self.policy.is_public_web() || public_web_session())
            && !self.client.public_web_dns_guarded()
        {
            return Err("ssrf_blocked:public_web_transport_unvalidated".to_owned());
        }
        self.client
            .get(HttpRequest {
                url,
                impersonate: "safari",
                timeout: self.timeout,
                headers: &PHASE0_HEADERS,
            })
            .await
    }
}

async fn reddit<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
) -> Phase0Result {
    let platform = Platform::Reddit;
    let mut attempts = Vec::new();
    let base = url.split('?').next().unwrap_or(url).trim_end_matches('/');
    let suffix = if base.contains("/comments/") {
        ".rss"
    } else {
        "/.rss"
    };
    let rss = format!("{base}{suffix}");
    match gate.get(&rss).await {
        Ok(response) => {
            let ok = response.status == 200
                && (response.text.contains("<rss") || response.text.contains("<feed"));
            attempts.push(attempt(
                platform,
                "rss",
                ok,
                response.status,
                &response.text,
                if ok { "feed" } else { "no-feed-markers" },
            ));
            if ok {
                return won(platform, "rss", &rss, response.text, attempts);
            }
        }
        Err(error) => attempts.push(attempt(platform, "rss", false, 0, "", &error)),
    }
    let suffix = if base.contains("/comments/") {
        ".json"
    } else {
        "/.json"
    };
    let json = format!("{base}{suffix}");
    match gate.get(&json).await {
        Ok(response) => {
            let ok = response.status == 200
                && matches!(response.text.trim_start().chars().next(), Some('{' | '['));
            let note = if ok {
                "json".to_owned()
            } else {
                format!("status={}", response.status)
            };
            attempts.push(attempt(
                platform,
                "json",
                ok,
                response.status,
                &response.text,
                &note,
            ));
            if ok {
                return won(platform, "json", &json, response.text, attempts);
            }
        }
        Err(error) => attempts.push(attempt(platform, "json", false, 0, "", &error)),
    }
    failed(platform, url, attempts)
}

fn tweet_id(url: &str) -> Option<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"/status(?:es)?/(\d+)").expect("fixed tweet ID pattern"))
        .captures(url)
        .and_then(|capture| capture.get(1))
        .map(|capture| capture.as_str().to_owned())
}

async fn x<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
    path: &str,
) -> Phase0Result {
    let platform = Platform::X;
    let mut attempts = Vec::new();
    if let Some(id) = tweet_id(url) {
        let target = format!("https://cdn.syndication.twimg.com/tweet-result?id={id}&token=a");
        match gate.get(&target).await {
            Ok(response) => match json_field(&response, "text") {
                Ok(ok) => {
                    let note = if ok {
                        "has-text".to_owned()
                    } else {
                        format!("status={}", response.status)
                    };
                    attempts.push(attempt(
                        platform,
                        "tweet-result",
                        ok,
                        response.status,
                        &response.text,
                        &note,
                    ));
                    if ok {
                        return won(platform, "tweet-result", url, response.text, attempts);
                    }
                }
                Err(error) => attempts.push(attempt(platform, "tweet-result", false, 0, "", error)),
            },
            Err(error) => attempts.push(attempt(platform, "tweet-result", false, 0, "", &error)),
        }
        let target = format!(
            "https://publish.twitter.com/oembed?url=https://twitter.com/i/status/{id}&omit_script=1"
        );
        match gate.get(&target).await {
            Ok(response) => match json_field(&response, "html") {
                Ok(ok) => {
                    let note = if ok {
                        "has-html".to_owned()
                    } else {
                        format!("status={}", response.status)
                    };
                    attempts.push(attempt(
                        platform,
                        "oembed",
                        ok,
                        response.status,
                        &response.text,
                        &note,
                    ));
                    if ok {
                        return won(platform, "oembed", &target, response.text, attempts);
                    }
                }
                Err(error) => attempts.push(attempt(platform, "oembed", false, 0, "", error)),
            },
            Err(error) => attempts.push(attempt(platform, "oembed", false, 0, "", &error)),
        }
    } else {
        let handle = path.trim_matches('/').split('/').next().unwrap_or("");
        let reserved = [
            "i",
            "search",
            "home",
            "explore",
            "messages",
            "notifications",
            "settings",
            "hashtag",
        ];
        if !handle.is_empty()
            && !reserved
                .iter()
                .any(|word| handle.eq_ignore_ascii_case(word))
        {
            let target = format!(
                "https://syndication.twitter.com/srv/timeline-profile/screen-name/{handle}"
            );
            for number in 1..=2 {
                let route = format!("syndication-timeline#{number}");
                match gate.get(&target).await {
                    Ok(response) => {
                        let ok = response.status == 200 && response.text.contains("__NEXT_DATA__");
                        let note = if ok {
                            "timeline".to_owned()
                        } else {
                            format!("status={}", response.status)
                        };
                        attempts.push(attempt(
                            platform,
                            &route,
                            ok,
                            response.status,
                            &response.text,
                            &note,
                        ));
                        if ok {
                            return won(
                                platform,
                                "syndication-timeline",
                                &target,
                                response.text,
                                attempts,
                            );
                        }
                    }
                    Err(error) => attempts.push(attempt(platform, &route, false, 0, "", &error)),
                }
            }
        }
    }
    failed(platform, url, attempts)
}

async fn youtube<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
) -> Phase0Result {
    let platform = Platform::Youtube;
    let mut attempts = Vec::new();
    if gate.scope_check.is_some_and(|check| !check(url)) {
        attempts.push(attempt(
            platform,
            "yt-dlp",
            false,
            0,
            "",
            "roe_out_of_scope",
        ));
        return failed(platform, url, attempts);
    }
    if gate.policy.is_public_web() || public_web_session() {
        attempts.push(attempt(
            platform,
            "yt-dlp",
            false,
            0,
            "",
            "yt-dlp is unavailable in public web sessions",
        ));
        return failed(platform, url, attempts);
    }
    let (allowed, reason) = gate.policy.classify_url(url);
    if !allowed {
        attempts.push(attempt(
            platform,
            "yt-dlp",
            false,
            0,
            "",
            &format!("ssrf_blocked:{reason}"),
        ));
        return failed(platform, url, attempts);
    }
    let timeout = gate.timeout.max(Duration::from_secs(60));
    match gate.client.yt_dlp(YtDlpRequest { url, timeout }).await {
        Ok(output) => {
            let ok = output.return_code == 0 && output.stdout.trim().starts_with('{');
            let note = if ok {
                "json".to_owned()
            } else {
                output.stderr.trim().chars().take(80).collect()
            };
            attempts.push(attempt(
                platform,
                "yt-dlp",
                ok,
                if ok { 200 } else { 0 },
                &output.stdout,
                &note,
            ));
            if ok {
                return won(platform, "yt-dlp", url, output.stdout, attempts);
            }
        }
        Err(YtDlpError::MissingBinary) => attempts.push(attempt(
            platform,
            "yt-dlp",
            false,
            0,
            "",
            "yt-dlp not installed",
        )),
        Err(YtDlpError::Exception(error)) => {
            attempts.push(attempt(platform, "yt-dlp", false, 0, "", &error))
        }
    }
    failed(platform, url, attempts)
}

const GITHUB_RESERVED: &[&str] = &[
    "orgs",
    "settings",
    "marketplace",
    "features",
    "about",
    "pricing",
    "login",
    "join",
    "sponsors",
    "topics",
    "search",
    "explore",
    "notifications",
    "new",
    "apps",
    "contact",
    "site",
    "collections",
];

async fn github<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
    path: &str,
) -> Phase0Result {
    let platform = Platform::Github;
    let segments: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    if segments.len() < 2
        || GITHUB_RESERVED
            .iter()
            .any(|word| segments[0].eq_ignore_ascii_case(word))
    {
        return failed(platform, url, Vec::new());
    }
    let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
    let target = format!("https://api.github.com/repos/{}/{repo}", segments[0]);
    json_route(
        gate,
        platform,
        url,
        &target,
        "repos-api",
        "full_name",
        "repo",
    )
    .await
}

async fn npm<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
    path: &str,
) -> Phase0Result {
    let platform = Platform::Npm;
    let Some((_, after)) = path.split_once("/package/") else {
        return failed(platform, url, Vec::new());
    };
    let package = after
        .trim_matches('/')
        .split_once("/v/")
        .map_or(after.trim_matches('/'), |(name, _)| name);
    if package.is_empty() {
        return failed(platform, url, Vec::new());
    }
    let target = format!("https://registry.npmjs.org/{package}");
    json_route(gate, platform, url, &target, "registry", "name", "pkg").await
}

async fn pypi<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    url: &str,
    path: &str,
) -> Phase0Result {
    let platform = Platform::Pypi;
    let segments: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    if segments.len() < 2 || !segments[0].eq_ignore_ascii_case("project") {
        return failed(platform, url, Vec::new());
    }
    let target = format!("https://pypi.org/pypi/{}/json", segments[1]);
    json_route(gate, platform, url, &target, "json-api", "info", "pkg").await
}

async fn json_route<C: Phase0Client, R: DnsResolver + Sync>(
    gate: &Gate<'_, C, R>,
    platform: Platform,
    url: &str,
    target: &str,
    route: &str,
    field: &str,
    success_note: &str,
) -> Phase0Result {
    let mut attempts = Vec::new();
    match gate.get(target).await {
        Ok(response) => match json_field(&response, field) {
            Ok(ok) => {
                let note = if ok {
                    success_note.to_owned()
                } else {
                    format!("status={}", response.status)
                };
                attempts.push(attempt(
                    platform,
                    route,
                    ok,
                    response.status,
                    &response.text,
                    &note,
                ));
                if ok {
                    return won(platform, route, target, response.text, attempts);
                }
            }
            Err(error) => attempts.push(attempt(platform, route, false, 0, "", error)),
        },
        Err(error) => attempts.push(attempt(platform, route, false, 0, "", &error)),
    }
    failed(platform, url, attempts)
}

/// Return `None` for unrecognized hosts; recognized route failures fall through
/// to the generic grid while retaining their attempt records. Invalid netlocs
/// retain the Python exception boundary for the later fetch-chain wrapper.
pub async fn route<C: Phase0Client, R: DnsResolver + Sync>(
    client: &C,
    policy: &SafetyPolicy<R>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    url: &str,
    timeout: Duration,
) -> Result<Option<Phase0Result>, String> {
    let Some((host, path)) = parts(url)? else {
        return Ok(None);
    };
    let Some(platform) = detect(host) else {
        return Ok(None);
    };
    let gate = Gate {
        client,
        policy,
        scope_check,
        timeout,
    };
    Ok(Some(match platform {
        Platform::Reddit => reddit(&gate, url).await,
        Platform::X => x(&gate, url, &path).await,
        Platform::Youtube => youtube(&gate, url).await,
        Platform::Github => github(&gate, url, &path).await,
        Platform::Npm => npm(&gate, url, &path).await,
        Platform::Pypi => pypi(&gate, url, &path).await,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PublicDns;

    impl DnsResolver for PublicDns {
        fn resolve(&self, _: &str, _: u16) -> Result<Vec<String>, String> {
            Ok(vec!["8.8.8.8".to_owned()])
        }
    }

    #[test]
    fn python_low_level_gate_cases_match() {
        let fixtures: Value =
            serde_json::from_str(include_str!("../tests/fixtures/phase0.json")).unwrap();
        let policy = SafetyPolicy::new(PublicDns, false, false);
        for case in fixtures["gates"].as_array().unwrap() {
            let allow = |_: &str| true;
            let deny = |_: &str| false;
            let scope: &(dyn Fn(&str) -> bool + Sync) = if case["scope_allowed"] == true {
                &allow
            } else {
                &deny
            };
            let error = check_target(&policy, Some(scope), "http://127.0.0.1/private").unwrap_err();
            assert_eq!(case["error_type"], "_PhaseBlocked");
            assert_eq!(error, case["error"].as_str().unwrap(), "{}", case["name"]);
        }
    }
}
