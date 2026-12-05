//! Generic six-layer validation for fetched web responses.
//!
//! The transport provides a typed response view. Parsing failures in a
//! transport adapter should be surfaced as an unknown verdict before calling
//! this validator.

use std::sync::OnceLock;

use regex::Regex;
use scraper::{Html, Selector};
use serde::Serialize;
use serde_json::Value;

const HARD_CHALLENGE_MARKERS: [&str; 9] = [
    "sec-if-cpt-container",
    "Powered and protected by Akamai",
    "Just a moment...",
    "cf-chl-bypass",
    "Attention Required! | Cloudflare",
    "<title>Bot Challenge</title>",
    "The requested URL was rejected",
    "Request unsuccessful. Incapsula",
    "Please enable JS and disable any ad blocker",
];

const SOFT_CHALLENGE_MARKERS: [&str; 4] = [
    "access denied",
    "checking your browser",
    "datadome",
    "captcha",
];
const PYTHON_JSON_CONSTANTS: [&[u8]; 3] = [b"-Infinity", b"Infinity", b"NaN"];

pub const SMALL_BODY_THRESHOLD: usize = 3000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    StrongOk,
    WeakOk,
    SuspectOk,
    Challenge,
    Blocked,
    RateLimited,
    AuthRequired,
    NotFound,
    Unknown,
}

pub const TERMINAL_NONSUCCESS: [Verdict; 3] = [
    Verdict::AuthRequired,
    Verdict::NotFound,
    Verdict::RateLimited,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationResult {
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    pub matched_selectors: Vec<String>,
    pub body_size: usize,
    pub status: i64,
}

impl ValidationResult {
    fn new(status: i64, body_size: usize) -> Self {
        Self {
            verdict: Verdict::Unknown,
            reasons: Vec::new(),
            matched_selectors: Vec::new(),
            body_size,
            status,
        }
    }

    pub fn ok(&self) -> bool {
        matches!(self.verdict, Verdict::StrongOk | Verdict::WeakOk)
    }

    /// Map an adapter error to the source's parse-error envelope.
    pub fn parse_error(error: impl std::fmt::Display) -> Self {
        let mut result = Self::new(0, 0);
        result.reasons.push(format!("parse_error:{error}"));
        result
    }
}

/// The immutable fields read from either a curl or browser response.
pub struct ResponseView<'a> {
    pub status: i64,
    pub text: &'a str,
    pub raw_content: Option<&'a [u8]>,
    pub headers: &'a [(&'a str, &'a str)],
    pub cookies: &'a [(&'a str, &'a str)],
}

impl<'a> ResponseView<'a> {
    pub fn new(status: i64, text: &'a str) -> Self {
        Self {
            status,
            text,
            raw_content: None,
            headers: &[],
            cookies: &[],
        }
    }

    fn body_size(&self) -> usize {
        self.raw_content.map_or(self.text.len(), <[u8]>::len)
    }

    fn content_type(&self) -> String {
        self.headers
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
            .map_or_else(String::new, |(_, value)| value.to_lowercase())
    }

    fn abck_unresolved(&self) -> bool {
        self.cookies
            .iter()
            .rev()
            .find(|(key, _)| *key == "_abck")
            .is_some_and(|(_, value)| !value.is_empty() && value.contains("~-1~"))
    }
}

pub struct ValidationOptions<'a> {
    pub success_selectors: &'a [&'a str],
    pub known_bad_sizes: &'a [usize],
    pub size_tolerance: usize,
}

impl Default for ValidationOptions<'_> {
    fn default() -> Self {
        Self {
            success_selectors: &[],
            known_bad_sizes: &[],
            size_tolerance: 20,
        }
    }
}

/// Apply status, hard-marker, size, JSON, selector and soft-signal layers.
pub fn validate(response: &ResponseView<'_>, options: &ValidationOptions<'_>) -> ValidationResult {
    let status = response.status;
    let size = response.body_size();
    let mut result = ValidationResult::new(status, size);

    match status {
        429 => {
            result.verdict = Verdict::RateLimited;
            result.reasons.push("status=429".into());
            return result;
        }
        401 | 407 => {
            result.verdict = Verdict::AuthRequired;
            result.reasons.push(format!("status={status}"));
            return result;
        }
        404 | 410 => {
            result.verdict = Verdict::NotFound;
            result.reasons.push(format!("status={status}"));
            return result;
        }
        500..=599 => {
            result.verdict = Verdict::Blocked;
            result.reasons.push(format!("status={status}"));
            return result;
        }
        0 => {
            result.reasons.push("status=0".into());
            return result;
        }
        _ => {}
    }

    let lowered = response.text.to_lowercase();
    let hard_hits: Vec<_> = HARD_CHALLENGE_MARKERS
        .iter()
        .filter(|marker| lowered.contains(marker.to_lowercase().as_str()))
        .take(3)
        .map(|marker| format!("hard:{marker}"))
        .collect();
    if !hard_hits.is_empty() {
        result.verdict = Verdict::Challenge;
        result.reasons = hard_hits;
        return result;
    }

    if let Some(bad) = options
        .known_bad_sizes
        .iter()
        .find(|bad| size.abs_diff(**bad) <= options.size_tolerance)
    {
        result.verdict = Verdict::Challenge;
        result.reasons.push(format!("size_fp:{size}~{bad}"));
        return result;
    }

    let content_type = response.content_type();
    let looks_json = content_type.contains("json")
        || response
            .text
            .trim_start()
            .chars()
            .next()
            .is_some_and(|first| matches!(first, '{' | '['));
    if looks_json && let Some(nonempty) = json_state(response.text) {
        if !(200..=299).contains(&status) {
            result.verdict = Verdict::Blocked;
            result
                .reasons
                .push(format!("status={status}:json_error_body"));
            return result;
        }
        result.verdict = if nonempty {
            Verdict::WeakOk
        } else {
            Verdict::SuspectOk
        };
        result
            .reasons
            .push(if nonempty { "json_ok" } else { "json_empty" }.into());
        return result;
    }

    let abck_bad = response.abck_unresolved();
    if !options.success_selectors.is_empty() {
        let document = Html::parse_document(response.text);
        for &selector_text in options.success_selectors {
            if let Ok(selector) = Selector::parse(selector_text)
                && document.select(&selector).next().is_some()
            {
                result.matched_selectors.push(selector_text.to_owned());
            }
        }
        if !result.matched_selectors.is_empty() {
            result.verdict = if abck_bad {
                result.reasons.push("abck_unresolved".into());
                Verdict::SuspectOk
            } else {
                Verdict::StrongOk
            };
            return result;
        }
        result.verdict = Verdict::Challenge;
        result.reasons.push("no_success_selector".into());
        return result;
    }

    let soft_hits: Vec<_> = SOFT_CHALLENGE_MARKERS
        .iter()
        .filter(|marker| lowered.contains(**marker))
        .take(3)
        .map(|marker| format!("soft:{marker}"))
        .collect();
    if !soft_hits.is_empty() {
        result.verdict = Verdict::Challenge;
        result.reasons = soft_hits;
        return result;
    }

    if size < SMALL_BODY_THRESHOLD {
        if looks_complete_content_page(response.text, &lowered) {
            result.verdict = Verdict::WeakOk;
            result.reasons.push(format!("small_but_complete:{size}"));
        } else {
            result.verdict = Verdict::Challenge;
            result.reasons.push(format!("tiny_body:{size}"));
        }
        return result;
    }

    if abck_bad {
        result.verdict = Verdict::SuspectOk;
        result.reasons.push("abck_unresolved".into());
        return result;
    }

    result.verdict = Verdict::WeakOk;
    result
}

fn json_state(text: &str) -> Option<bool> {
    parse_python_json(text).map(|value| match value {
        Value::Null => false,
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::String(value) => !value.is_empty(),
        _ => true,
    })
}

fn parse_python_json(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Some(value);
    }
    // Python's json.loads accepts these three non-standard number constants.
    // Replacing only value tokens outside strings preserves the empty/non-empty
    // distinction needed by this validator without accepting malformed JSON.
    let bytes = text.as_bytes();
    let mut rewritten = Vec::with_capacity(bytes.len());
    let mut index = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut previous = None;
    let mut changed = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            rewritten.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            rewritten.push(byte);
            previous = Some(byte);
            index += 1;
            continue;
        }
        let token = PYTHON_JSON_CONSTANTS
            .into_iter()
            .find(|token| bytes[index..].starts_with(token));
        if let Some(token) = token {
            let at_value_start = previous.is_none_or(|byte| matches!(byte, b':' | b',' | b'['));
            let after = bytes[index + token.len()..]
                .iter()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace());
            let at_value_end = after.is_none_or(|byte| matches!(byte, b',' | b']' | b'}'));
            if at_value_start && at_value_end {
                rewritten.push(b'0');
                previous = Some(b'0');
                index += token.len();
                changed = true;
                continue;
            }
        }
        rewritten.push(byte);
        if !byte.is_ascii_whitespace() {
            previous = Some(byte);
        }
        index += 1;
    }
    if !changed {
        return None;
    }
    serde_json::from_slice(&rewritten).ok()
}

fn looks_complete_content_page(text: &str, lowered: &str) -> bool {
    if !lowered.contains("</html>") && !lowered.contains("</body>") {
        return false;
    }
    static SCRIPT_STYLE: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let without_script_style = SCRIPT_STYLE
        .get_or_init(|| {
            Regex::new(r"(?is)<script[^>]*>.*?</script>|<style[^>]*>.*?</style>")
                .expect("static script/style regex")
        })
        .replace_all(text, " ");
    let visible = TAG
        .get_or_init(|| Regex::new(r"(?s)<[^>]+>").expect("static HTML-tag regex"))
        .replace_all(&without_script_style, " ");
    visible
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .count()
        >= 64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(status: i64, text: &str) -> ValidationResult {
        validate(
            &ResponseView::new(status, text),
            &ValidationOptions::default(),
        )
    }

    #[test]
    fn status_layer_precedes_challenge_markers() {
        for (status, verdict, reason) in [
            (429, Verdict::RateLimited, "status=429"),
            (401, Verdict::AuthRequired, "status=401"),
            (407, Verdict::AuthRequired, "status=407"),
            (404, Verdict::NotFound, "status=404"),
            (410, Verdict::NotFound, "status=410"),
            (503, Verdict::Blocked, "status=503"),
            (0, Verdict::Unknown, "status=0"),
        ] {
            let result = check(status, "Just a moment...");
            assert_eq!(result.verdict, verdict, "{status}");
            assert_eq!(result.reasons, [reason], "{status}");
            assert!(!result.ok());
        }
        assert_eq!(
            TERMINAL_NONSUCCESS,
            [
                Verdict::AuthRequired,
                Verdict::NotFound,
                Verdict::RateLimited
            ]
        );
    }

    #[test]
    fn hard_markers_win_before_size_json_and_selectors_in_source_order() {
        let body = "<article>Just a moment... Powered and protected by Akamai <title>Bot Challenge</title> The requested URL was rejected</article>";
        let result = validate(
            &ResponseView::new(200, body),
            &ValidationOptions {
                success_selectors: &["article"],
                known_bad_sizes: &[body.len()],
                ..ValidationOptions::default()
            },
        );
        assert_eq!(result.verdict, Verdict::Challenge);
        assert_eq!(
            result.reasons,
            [
                "hard:Powered and protected by Akamai",
                "hard:Just a moment...",
                "hard:<title>Bot Challenge</title>",
            ]
        );
    }

    #[test]
    fn size_fingerprint_uses_raw_bytes_and_tolerance_before_selector() {
        let body = "<article>ok</article>";
        let result = validate(
            &ResponseView::new(200, body),
            &ValidationOptions {
                success_selectors: &["article"],
                known_bad_sizes: &[21],
                ..ValidationOptions::default()
            },
        );
        assert_eq!(result.body_size, 21);
        assert_eq!(result.verdict, Verdict::Challenge);
        assert_eq!(result.reasons, ["size_fp:21~21"]);

        let raw = [b'x'; 21];
        let unicode_body = "🙂".repeat(1000);
        let response = ResponseView {
            raw_content: Some(&raw),
            ..ResponseView::new(200, &unicode_body)
        };
        let result = validate(
            &response,
            &ValidationOptions {
                known_bad_sizes: &[31],
                ..ValidationOptions::default()
            },
        );
        assert_eq!(result.reasons, ["size_fp:21~31"]);
        assert_eq!(result.body_size, 21);
        assert_eq!(check(200, &unicode_body).body_size, 4000);
        assert_eq!(check(200, &unicode_body).verdict, Verdict::WeakOk);
    }

    #[test]
    fn json_layer_recognizes_tiny_success_empty_body_and_proxy_error() {
        for (body, verdict, reason) in [
            ("{}", Verdict::SuspectOk, "json_empty"),
            ("[]", Verdict::SuspectOk, "json_empty"),
            ("null", Verdict::Challenge, "tiny_body:4"),
            (r#""""#, Verdict::Challenge, "tiny_body:2"),
            (r#"{"items":[1,2]}"#, Verdict::WeakOk, "json_ok"),
        ] {
            let result = check(200, body);
            assert_eq!(result.verdict, verdict, "{body}");
            assert_eq!(result.reasons, [reason], "{body}");
        }
        let body = r#"{"error":"unsupported_l7_protocol"}"#;
        for status in [403, 406, 418] {
            let result = validate(
                &ResponseView::new(status, body),
                &ValidationOptions {
                    success_selectors: &["article"],
                    ..ValidationOptions::default()
                },
            );
            assert_eq!(result.verdict, Verdict::Blocked);
            assert_eq!(result.reasons, [format!("status={status}:json_error_body")]);
        }
        let content_type = [("Content-Type", "application/problem+JSON")];
        let response = ResponseView {
            headers: &content_type,
            ..ResponseView::new(200, r#""payload""#)
        };
        assert_eq!(
            validate(&response, &ValidationOptions::default()).verdict,
            Verdict::WeakOk
        );
        for body in [
            "NaN",
            "Infinity",
            "-Infinity",
            "[NaN]",
            r#"{"v":NaN}"#,
            r#"{"v":NaN,"s":"Infinity"}"#,
        ] {
            let response = ResponseView {
                headers: &content_type,
                ..ResponseView::new(200, body)
            };
            let result = validate(&response, &ValidationOptions::default());
            assert_eq!(result.verdict, Verdict::WeakOk, "{body}");
            assert_eq!(result.reasons, ["json_ok"], "{body}");
        }
        let response = ResponseView {
            headers: &content_type,
            ..ResponseView::new(200, "null")
        };
        assert_eq!(
            validate(&response, &ValidationOptions::default()).reasons,
            ["json_empty"]
        );
        assert_eq!(parse_python_json(r#"{"v":NaNfoo}"#), None);
    }

    #[test]
    fn selector_proof_overrides_soft_marker_but_not_unresolved_sensor() {
        let body = "<article id='post'>captcha in genuine content</article>";
        let options = ValidationOptions {
            success_selectors: &["bad[", "article#post", "article#post"],
            ..ValidationOptions::default()
        };
        let result = validate(&ResponseView::new(200, body), &options);
        assert_eq!(result.verdict, Verdict::StrongOk);
        assert_eq!(result.matched_selectors, ["article#post", "article#post"]);
        assert!(result.reasons.is_empty());

        let cookies = [("_abck", "abc~-1~xyz")];
        let response = ResponseView {
            cookies: &cookies,
            ..ResponseView::new(200, body)
        };
        let result = validate(&response, &options);
        assert_eq!(result.verdict, Verdict::SuspectOk);
        assert_eq!(result.reasons, ["abck_unresolved"]);
        assert!(!result.matched_selectors.is_empty());
        assert!(!result.ok());

        let result = validate(
            &ResponseView::new(200, body),
            &ValidationOptions {
                success_selectors: &["missing"],
                ..ValidationOptions::default()
            },
        );
        assert_eq!(result.verdict, Verdict::Challenge);
        assert_eq!(result.reasons, ["no_success_selector"]);
    }

    #[test]
    fn soft_markers_tiny_body_and_complete_short_page_follow_source_order() {
        let soft = "access denied checking your browser datadome captcha";
        let result = check(200, soft);
        assert_eq!(result.verdict, Verdict::Challenge);
        assert_eq!(
            result.reasons,
            [
                "soft:access denied",
                "soft:checking your browser",
                "soft:datadome",
            ]
        );
        assert_eq!(check(204, "").reasons, ["tiny_body:0"]);

        let full = format!("<html><body>{}</body></html>", "visible content ".repeat(6));
        let result = check(200, &full);
        assert_eq!(result.verdict, Verdict::WeakOk);
        assert_eq!(
            result.reasons,
            [format!("small_but_complete:{}", full.len())]
        );

        let script_only = format!(
            "<html><body><script>{}</script></body></html>",
            "x".repeat(90)
        );
        assert_eq!(check(200, &script_only).verdict, Verdict::Challenge);
        let mixed_close = format!(
            "<html><body><script>{}</style></body></html>",
            "x".repeat(70)
        );
        assert_eq!(check(200, &mixed_close).verdict, Verdict::WeakOk);
    }

    #[test]
    fn large_unresolved_sensor_is_suspect_and_result_json_matches_contract() {
        let cookies = [("_abck", "abc~-1~xyz")];
        let body = "x".repeat(SMALL_BODY_THRESHOLD + 100);
        let result = validate(
            &ResponseView {
                cookies: &cookies,
                ..ResponseView::new(200, &body)
            },
            &ValidationOptions::default(),
        );
        assert_eq!(result.verdict, Verdict::SuspectOk);
        assert_eq!(result.reasons, ["abck_unresolved"]);
        assert!(!result.ok());
        assert_eq!(
            serde_json::to_value(&result).expect("serializable"),
            json!({
                "verdict":"suspect_ok",
                "reasons":["abck_unresolved"],
                "matched_selectors":[],
                "body_size":3100,
                "status":200
            })
        );
        assert_eq!(
            ValidationResult::parse_error("boom").reasons,
            ["parse_error:boom"]
        );
    }
}
