use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

const AGENT_BROWSER: &str = "agent browser (browser_* tools): browser_navigate → browser_network_list → find an /api, /graphql or *.json endpoint → web_fetch that API URL; or browser_snapshot / browser_markdown for the rendered page";
const USER_HINT: &str = "user_hint retry: fetch(url, user_hint={'impersonate_first': 'safari_ios'|'chrome', 'referer_strategy': 'none'}) and/or device_class='mobile'";
const RATE_LIMITED_HINT: &str = "rate-limited (429) — transient: back off a few seconds then retry; a different TLS family or the agent browser tools (browser_navigate) often clear it. Do NOT hammer the grid.";
const GRID_HINT: &str = "generic-grid: NOT exhausted — re-run fetch() with max_attempts=None";
pub const R7_HINT: &str = "Hint (API-first): a WAF is blocking the HTML route. Open the page with the agent browser (browser_navigate), list its traffic with browser_network_list, find an /api, /graphql or *.json endpoint and web_fetch that URL — API layers are often lightly protected and clear with curl_cffi alone.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub phase: String,
    pub executor: String,
    pub url: String,
    pub url_transform: String,
    #[serde(deserialize_with = "deserialize_present_option")]
    pub impersonate: Option<String>,
    pub referer: String,
    #[serde(default)]
    pub status: i64,
    #[serde(default)]
    pub body_size: usize,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub elapsed_s: f64,
    #[serde(default)]
    pub error: Option<String>,
}

impl Attempt {
    pub fn to_dict(&self) -> Value {
        serde_json::to_value(self).expect("Attempt contains only JSON values")
    }
}

fn deserialize_present_option<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseSnapshot {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "ResponseUrl::is_missing")]
    pub url: ResponseUrl,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ResponseUrl {
    #[default]
    Missing,
    Null,
    Text(String),
}

impl ResponseUrl {
    fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl<'de> Deserialize<'de> for ResponseUrl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<String>::deserialize(deserializer)? {
            Some(url) => Self::Text(url),
            None => Self::Null,
        })
    }
}

impl Serialize for ResponseUrl {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text(url) => serializer.serialize_str(url),
            Self::Missing | Self::Null => serializer.serialize_none(),
        }
    }
}

impl ResponseSnapshot {
    fn content(&self) -> String {
        self.text.clone().unwrap_or_default()
    }

    fn final_url(&self, attempt: &Attempt) -> String {
        match &self.url {
            ResponseUrl::Missing => attempt.url.clone(),
            ResponseUrl::Null => "None".to_owned(),
            ResponseUrl::Text(url) => url.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedResponse {
    pub response: Option<ResponseSnapshot>,
    pub attempt: Attempt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportProgress {
    pub trace: Vec<Attempt>,
    pub profile_used: Option<String>,
    pub planned_attempts: usize,
    pub executed_attempts: usize,
    pub grid_exhausted: bool,
    pub stop_reason: String,
    pub last: Option<ObservedResponse>,
    pub best_suspect: Option<ObservedResponse>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FetchResult {
    pub ok: bool,
    pub content: String,
    pub final_url: String,
    pub verdict: String,
    pub profile_used: Option<String>,
    pub trace: Vec<Attempt>,
    pub summary: String,
    pub planned_attempts: usize,
    pub executed_attempts: usize,
    pub grid_exhausted: bool,
    pub stop_reason: String,
    pub untried_routes: Vec<String>,
    pub needs_agent_browser: bool,
}

impl FetchResult {
    pub fn to_dict(&self) -> Value {
        json!({
            "ok": self.ok,
            "final_url": self.final_url,
            "verdict": self.verdict,
            "profile_used": self.profile_used,
            "trace": self.trace,
            "summary": self.summary,
            "content_length": self.content.chars().count(),
            "planned_attempts": self.planned_attempts,
            "executed_attempts": self.executed_attempts,
            "grid_exhausted": self.grid_exhausted,
            "stop_reason": self.stop_reason,
            "untried_routes": self.untried_routes,
            "needs_agent_browser": self.needs_agent_browser,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinningRoute {
    pub transform: String,
    pub impersonate: String,
    pub referer: String,
    pub phase: String,
}

pub fn winning_route(result: &FetchResult) -> Option<WinningRoute> {
    result.trace.iter().rev().find_map(|attempt| {
        let impersonate = attempt.impersonate.as_ref().filter(|s| !s.is_empty())?;
        if matches!(attempt.verdict.as_str(), "strong_ok" | "weak_ok")
            && matches!(attempt.phase.as_str(), "probe" | "grid")
            && attempt.executor == "curl_cffi"
        {
            Some(WinningRoute {
                transform: attempt.url_transform.clone(),
                impersonate: impersonate.clone(),
                referer: attempt.referer.clone(),
                phase: attempt.phase.clone(),
            })
        } else {
            None
        }
    })
}

pub fn untried_routes(stop_reason: &str, grid_exhausted: bool) -> (Vec<String>, bool) {
    if matches!(stop_reason, "auth_required" | "not_found") {
        return (Vec::new(), false);
    }

    let mut routes = Vec::with_capacity(3);
    if stop_reason == "rate_limited" {
        routes.push(RATE_LIMITED_HINT.to_owned());
    } else if stop_reason == "budget" || !grid_exhausted {
        routes.push(GRID_HINT.to_owned());
    }
    routes.push(AGENT_BROWSER.to_owned());
    routes.push(USER_HINT.to_owned());
    (routes, true)
}

pub(crate) fn safety_error(error: &str) -> bool {
    error == "_PhaseBlocked"
        || error.starts_with("ssrf_redirect_blocked:")
        || error.starts_with("roe_redirect_blocked:")
        || error.starts_with("ssrf_blocked:")
        || error.starts_with("roe_out_of_scope:")
}

pub(crate) fn safety_refusal(trace: &[Attempt]) -> bool {
    trace
        .iter()
        .any(|attempt| attempt.error.as_deref().is_some_and(safety_error))
}

pub fn format_summary(trace: &[Attempt], profile: Option<&str>, stop_reason: &str) -> String {
    let verdicts = trace
        .iter()
        .take(5)
        .map(|attempt| attempt.verdict.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let profile_text = profile.unwrap_or("None");
    let mut summary = format!(
        "failed after {} attempts; profile={profile_text}; stop={stop_reason}; verdicts={verdicts}{}",
        trace.len(),
        if trace.len() > 5 { "..." } else { "" }
    );
    if matches!(
        profile,
        Some(
            "akamai_bot_manager"
                | "cloudflare_turnstile"
                | "datadome_probable"
                | "perimeterx_human"
                | "f5_big_ip"
                | "aws_waf"
        )
    ) && !safety_refusal(trace)
        && trace
            .iter()
            .filter(|attempt| attempt.verdict == "challenge")
            .count()
            >= 3
    {
        summary.push('\n');
        summary.push_str(R7_HINT);
    }
    summary
}

pub fn build_result(observation: &ObservedResponse, progress: ReportProgress) -> FetchResult {
    let attempt = &observation.attempt;
    FetchResult {
        ok: true,
        content: observation
            .response
            .as_ref()
            .map(ResponseSnapshot::content)
            .unwrap_or_default(),
        final_url: observation
            .response
            .as_ref()
            .map(|response| response.final_url(attempt))
            .unwrap_or_else(|| attempt.url.clone()),
        verdict: attempt.verdict.clone(),
        profile_used: progress.profile_used,
        trace: progress.trace,
        summary: format!(
            "{} {} + {} + referer:{} → {}",
            attempt.executor,
            attempt.impersonate.as_deref().unwrap_or("None"),
            attempt.url_transform,
            attempt.referer,
            attempt.verdict
        ),
        planned_attempts: progress.planned_attempts,
        executed_attempts: progress.executed_attempts,
        grid_exhausted: progress.grid_exhausted,
        stop_reason: progress.stop_reason,
        untried_routes: Vec::new(),
        needs_agent_browser: false,
    }
}

pub fn give_up(progress: ReportProgress) -> FetchResult {
    let (untried_routes, needs_agent_browser) =
        untried_routes(&progress.stop_reason, progress.grid_exhausted);
    let chosen = progress.best_suspect.as_ref().or(progress.last.as_ref());
    let (content, final_url, verdict) = match chosen {
        Some(observation) => (
            observation
                .response
                .as_ref()
                .map(ResponseSnapshot::content)
                .unwrap_or_default(),
            observation
                .response
                .as_ref()
                .map(|response| response.final_url(&observation.attempt))
                .unwrap_or_else(|| observation.attempt.url.clone()),
            observation.attempt.verdict.clone(),
        ),
        None => (String::new(), String::new(), "unknown".to_owned()),
    };
    FetchResult {
        ok: false,
        content,
        final_url,
        verdict,
        profile_used: progress.profile_used.clone(),
        summary: format_summary(
            &progress.trace,
            progress.profile_used.as_deref(),
            &progress.stop_reason,
        ),
        trace: progress.trace,
        planned_attempts: progress.planned_attempts,
        executed_attempts: progress.executed_attempts,
        grid_exhausted: progress.grid_exhausted,
        stop_reason: progress.stop_reason,
        untried_routes,
        needs_agent_browser,
    }
}
