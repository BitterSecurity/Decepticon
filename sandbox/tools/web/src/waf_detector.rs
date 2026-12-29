//! Site-independent WAF profile loading and ranked response detection.
//!
//! The profile catalog is data, not a list of target sites. Its order matters:
//! Python's stable confidence sort leaves tied hits in YAML order.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use glob::Pattern;
use serde::Deserialize;
use serde_yaml_ng::Value;

pub const BUNDLED_PROFILES: &str = include_str!("../assets/waf_profiles.yaml");

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Detectors {
    pub cookie: Vec<String>,
    pub header: Vec<String>,
    pub server_contains: Vec<String>,
    pub body: Vec<String>,
}

impl Detectors {
    fn is_empty(&self) -> bool {
        self.cookie.is_empty()
            && self.header.is_empty()
            && self.server_contains.is_empty()
            && self.body.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ConfidenceRules {
    pub strong: Option<usize>,
    pub weak: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct WafProfile {
    pub detectors: Detectors,
    pub confidence_rules: Option<ConfidenceRules>,
    pub capabilities_needed: Vec<String>,
    pub tls_impersonate_candidates: Vec<Vec<String>>,
    pub tls_impersonate_avoid: Vec<String>,
    pub referer_strategies: Vec<String>,
    pub url_transform_order: Vec<String>,
    pub known_bad_sizes: Vec<usize>,
    pub fallback_when_challenge: Vec<String>,
    pub notes: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl WafProfile {
    fn in_code_fallback() -> Self {
        Self {
            confidence_rules: Some(ConfidenceRules {
                strong: Some(0),
                weak: Some(0),
            }),
            capabilities_needed: vec!["needs_js_exec".to_owned()],
            tls_impersonate_candidates: vec![
                vec![
                    "safari".to_owned(),
                    "chrome".to_owned(),
                    "firefox".to_owned(),
                ],
                vec!["safari_ios".to_owned(), "chrome_android".to_owned()],
            ],
            referer_strategies: vec![
                "self_root".to_owned(),
                "google_search".to_owned(),
                "none".to_owned(),
            ],
            url_transform_order: vec!["original".to_owned(), "mobile_subdomain".to_owned()],
            fallback_when_challenge: vec!["playwright_real_chrome".to_owned()],
            notes: "in-code default — waf_profiles.yaml unavailable".to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectionHit {
    pub profile_id: String,
    pub confidence: f64,
    pub signals: Vec<String>,
}

/// Header and cookie pairs keep their source order. Values are never used as
/// site identities; only configured WAF artifact names and body strings match.
#[derive(Default)]
pub struct ResponseView<'a> {
    pub text: &'a str,
    pub cookies: &'a [(&'a str, &'a str)],
    pub headers: &'a [(&'a str, &'a str)],
}

/// Loading returns the diagnostic alongside the catalog. Unlike Python's
/// process-global last-load-error, one run cannot overwrite another's result.
pub struct ProfileCatalog {
    profiles: Vec<ProfileEntry>,
    /// YAML keys beginning with `_` are retained as data but never scored.
    pub metadata: Vec<(String, Value)>,
    pub load_warning: Option<String>,
}

struct ProfileEntry {
    id: String,
    profile: WafProfile,
    /// Python `load_profile` distinguishes `{}` from a nonempty mapping even
    /// when the latter's typed fields all hold default values.
    source_truthy: bool,
}

struct ParsedProfiles {
    metadata: Vec<(String, Value)>,
    profiles: Vec<ProfileEntry>,
}

impl ProfileCatalog {
    pub fn bundled() -> Self {
        Self::from_yaml(BUNDLED_PROFILES)
    }

    pub fn from_path(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(source) => Self::from_yaml(&source),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Self::fallback(format!("waf_profiles.yaml not found at {}", path.display()))
            }
            Err(error) => Self::fallback(format!("profile loader: {error}")),
        }
    }

    pub fn from_yaml(source: &str) -> Self {
        match parse_profiles(source) {
            Ok(ParsedProfiles { metadata, profiles }) => Self {
                profiles,
                metadata,
                load_warning: None,
            },
            Err(warning) => Self::fallback(warning),
        }
    }

    fn fallback(warning: String) -> Self {
        Self {
            profiles: vec![ProfileEntry {
                id: "unknown_challenge".to_owned(),
                profile: WafProfile::in_code_fallback(),
                source_truthy: true,
            }],
            metadata: Vec::new(),
            load_warning: Some(warning),
        }
    }

    pub fn profiles(&self) -> impl Iterator<Item = (&str, &WafProfile)> {
        self.profiles
            .iter()
            .map(|entry| (entry.id.as_str(), &entry.profile))
    }

    /// Python's `profiles.get(id) or profiles.get("unknown_challenge") or {}`.
    /// The absent final `{}` is represented by `None`.
    pub fn profile(&self, id: &str) -> Option<&WafProfile> {
        self.profiles
            .iter()
            .find(|entry| entry.id == id && entry.source_truthy)
            .or_else(|| {
                self.profiles
                    .iter()
                    .find(|entry| entry.id == "unknown_challenge" && entry.source_truthy)
            })
            .map(|entry| &entry.profile)
    }

    pub fn detect(&self, response: &ResponseView<'_>, min_confidence: f64) -> Vec<DetectionHit> {
        let mut hits = Vec::new();
        for entry in &self.profiles {
            if let Some(hit) = score_profile(&entry.id, &entry.profile, response)
                && hit.confidence >= min_confidence
            {
                hits.push(hit);
            }
        }
        // Stable sort: equal-confidence profiles keep their YAML order.
        hits.sort_by(|left, right| right.confidence.total_cmp(&left.confidence));
        if hits.is_empty() {
            hits.push(DetectionHit {
                profile_id: "unknown_challenge".to_owned(),
                confidence: 0.1,
                signals: vec!["fallback".to_owned()],
            });
        }
        hits
    }
}

fn parse_profiles(source: &str) -> Result<ParsedProfiles, String> {
    let parsed: Value =
        serde_yaml_ng::from_str(source).map_err(|error| format!("YAML parse error: {error}"))?;
    let Value::Mapping(mapping) = parsed else {
        return Err("waf_profiles.yaml has no usable profiles".to_owned());
    };
    let mut metadata = Vec::new();
    let mut profiles = Vec::new();
    for (key, value) in mapping {
        let Value::String(id) = key else {
            return Err("waf_profiles.yaml has a non-string profile name".to_owned());
        };
        if id.starts_with('_') {
            metadata.push((id, value));
            continue;
        }
        let source_truthy = matches!(&value, Value::Mapping(fields) if !fields.is_empty());
        let profile = serde_yaml_ng::from_value(value)
            .map_err(|error| format!("YAML parse error: {error}"))?;
        profiles.push(ProfileEntry {
            id,
            profile,
            source_truthy,
        });
    }
    if profiles.is_empty() {
        return Err("waf_profiles.yaml has no usable profiles".to_owned());
    }
    Ok(ParsedProfiles { metadata, profiles })
}

fn score_profile(
    id: &str,
    profile: &WafProfile,
    response: &ResponseView<'_>,
) -> Option<DetectionHit> {
    if id.starts_with('_') || (profile.detectors.is_empty() && id != "unknown_challenge") {
        return None;
    }
    let cookie_keys: Vec<&str> = response.cookies.iter().map(|(name, _)| *name).collect();
    let header_keys: Vec<&str> = response.headers.iter().map(|(name, _)| *name).collect();
    let mut signals = Vec::new();
    for pattern in matched_patterns(&cookie_keys, &profile.detectors.cookie) {
        signals.push(format!("cookie:{pattern}"));
    }
    for pattern in matched_patterns(&header_keys, &profile.detectors.header) {
        signals.push(format!("header:{pattern}"));
    }
    // Python lowercases header *names* but not values before searching server.
    let server = response
        .headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("server"))
        .map_or("", |(_, value)| *value);
    for needle in &profile.detectors.server_contains {
        if server.contains(&needle.to_lowercase()) {
            signals.push(format!("server:{needle}"));
        }
    }
    let lower_body = response.text.to_lowercase();
    for needle in &profile.detectors.body {
        if lower_body.contains(&needle.to_lowercase()) {
            signals.push(format!("body:{needle}"));
        }
    }
    if signals.is_empty() {
        return None;
    }
    let count = signals.len();
    let strong = profile
        .confidence_rules
        .as_ref()
        .and_then(|rules| rules.strong)
        .unwrap_or(2);
    let weak = profile
        .confidence_rules
        .as_ref()
        .and_then(|rules| rules.weak)
        .unwrap_or(1);
    let confidence = if count >= strong {
        0.9
    } else if count >= weak {
        0.6
    } else {
        0.3
    };
    Some(DetectionHit {
        profile_id: id.to_owned(),
        confidence,
        signals,
    })
}

fn matched_patterns(keys: &[&str], patterns: &[String]) -> Vec<String> {
    let lowercase_keys: Vec<String> = keys.iter().map(|key| key.to_lowercase()).collect();
    let mut hits = Vec::new();
    for pattern in patterns {
        let lowered = pattern.to_lowercase();
        let wildcard = pattern
            .bytes()
            .any(|byte| matches!(byte, b'*' | b'?' | b'['));
        let matches = if wildcard {
            match Pattern::new(&lowered) {
                Ok(glob) => lowercase_keys.iter().any(|key| glob.matches(key)),
                Err(_) => lowercase_keys.iter().any(|key| key == &lowered),
            }
        } else {
            lowercase_keys.iter().any(|key| key == &lowered)
        };
        if matches {
            hits.push(pattern.clone());
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{DetectionHit, ProfileCatalog, ResponseView, matched_patterns};

    fn hit(id: &str, confidence: f64, signals: &[&str]) -> DetectionHit {
        DetectionHit {
            profile_id: id.to_owned(),
            confidence,
            signals: signals.iter().map(|signal| (*signal).to_owned()).collect(),
        }
    }

    #[test]
    fn bundled_catalog_preserves_yaml_order_and_planner_fields() {
        let catalog = ProfileCatalog::bundled();
        assert!(catalog.load_warning.is_none());
        let ids: Vec<&str> = catalog.profiles().map(|(id, _)| id).collect();
        assert_eq!(
            ids,
            [
                "akamai_bot_manager",
                "cloudflare_turnstile",
                "f5_big_ip",
                "aws_waf",
                "datadome_probable",
                "perimeterx_human",
                "unknown_challenge",
            ]
        );
        assert_eq!(catalog.metadata.len(), 1);
        assert_eq!(catalog.metadata[0].0, "_meta");
        assert_eq!(catalog.metadata[0].1["schema_version"].as_u64(), Some(1));
        assert_eq!(
            catalog.metadata[0].1["last_reviewed"].as_str(),
            Some("2026-04-21")
        );
        let akamai = catalog.profile("akamai_bot_manager").unwrap();
        assert_eq!(
            akamai.capabilities_needed,
            ["needs_real_tls_stack", "needs_js_exec"]
        );
        assert_eq!(akamai.tls_impersonate_candidates[0][0], "safari");
        assert!(
            akamai
                .tls_impersonate_avoid
                .contains(&"chrome145".to_owned())
        );
        assert_eq!(akamai.referer_strategies, ["self_root"]);
        assert_eq!(akamai.url_transform_order, ["original", "mobile_subdomain"]);
        assert_eq!(
            akamai.fallback_when_challenge,
            ["curl_grid_exhaust", "playwright_real_chrome"]
        );
        assert_eq!(akamai.confidence_rules.as_ref().unwrap().strong, Some(2));
        assert!(akamai.known_bad_sizes.is_empty());
    }

    #[test]
    fn source_recorded_signals_and_confidence_are_preserved() {
        let catalog = ProfileCatalog::bundled();
        let akamai_cookie = [("_abck", "x")];
        let response = ResponseView {
            text: "... sec-if-cpt-container ...",
            cookies: &akamai_cookie,
            headers: &[],
        };
        assert_eq!(
            catalog.detect(&response, 0.0),
            [hit(
                "akamai_bot_manager",
                0.9,
                &["cookie:_abck", "body:sec-if-cpt-container"]
            )]
        );

        let header = [("X-Akamai-Transformed", "9")];
        assert_eq!(
            catalog.detect(
                &ResponseView {
                    text: "",
                    cookies: &[],
                    headers: &header,
                },
                0.0,
            ),
            [hit("akamai_bot_manager", 0.6, &["header:X-Akamai-*"])]
        );
        let f5_cookie = [("TS01ABC", "x")];
        assert_eq!(
            catalog.detect(
                &ResponseView {
                    text: "",
                    cookies: &f5_cookie,
                    headers: &[],
                },
                0.0,
            ),
            [hit("f5_big_ip", 0.6, &["cookie:TS01*"])]
        );
    }

    #[test]
    fn tied_hits_remain_in_yaml_order() {
        let catalog = ProfileCatalog::bundled();
        let cookies = [("cf_clearance", "x"), ("datadome", "y")];
        assert_eq!(
            catalog.detect(
                &ResponseView {
                    text: "",
                    cookies: &cookies,
                    headers: &[],
                },
                0.0,
            ),
            [
                hit("cloudflare_turnstile", 0.6, &["cookie:cf_clearance"]),
                hit("datadome_probable", 0.6, &["cookie:datadome"]),
            ]
        );
    }

    #[test]
    fn server_value_case_quirk_and_unconditional_unknown_fallback_match_python() {
        let catalog = ProfileCatalog::bundled();
        let mixed = [("Server", "AkamaiGHost")];
        assert_eq!(
            catalog.detect(
                &ResponseView {
                    text: "",
                    cookies: &[],
                    headers: &mixed,
                },
                0.0,
            ),
            [hit("unknown_challenge", 0.1, &["fallback"])]
        );
        let lower = [("Server", "akamaighost")];
        assert_eq!(
            catalog.detect(
                &ResponseView {
                    text: "",
                    cookies: &[],
                    headers: &lower,
                },
                0.0,
            ),
            [hit("akamai_bot_manager", 0.6, &["server:AkamaiGHost"])]
        );
        assert_eq!(
            catalog.detect(&ResponseView::default(), 0.95),
            [hit("unknown_challenge", 0.1, &["fallback"])]
        );
    }

    #[test]
    fn missing_invalid_and_empty_yaml_return_in_code_profile_with_warning() {
        let missing = ProfileCatalog::from_path(Path::new(
            "/nonexistent/decepticon-waf-profiles/waf_profiles.yaml",
        ));
        assert!(missing.load_warning.unwrap().contains("not found"));
        let invalid = ProfileCatalog::from_yaml("broken: [unterminated");
        assert!(
            invalid
                .load_warning
                .unwrap()
                .starts_with("YAML parse error:")
        );
        let invalid_shape = ProfileCatalog::from_yaml("bad_profile: []\n");
        assert!(invalid_shape.load_warning.is_some());
        assert!(invalid_shape.profile("missing").is_some());
        let empty = ProfileCatalog::from_yaml("_meta: {schema_version: 1}\n");
        assert_eq!(
            empty.load_warning.as_deref(),
            Some("waf_profiles.yaml has no usable profiles")
        );
        let fallback = empty.profile("missing").unwrap();
        assert!(fallback.notes.starts_with("in-code default"));
        assert_eq!(
            fallback.tls_impersonate_candidates[0],
            ["safari", "chrome", "firefox"]
        );
    }

    #[test]
    fn empty_profile_mapping_falls_back_but_nonempty_mapping_is_truthy() {
        let catalog = ProfileCatalog::from_yaml(
            "empty: {}\nmeaningful: {detectors: {}}\nunknown_challenge: {notes: fallback}\n",
        );
        assert_eq!(catalog.profile("empty").unwrap().notes, "fallback");
        assert_eq!(catalog.profile("meaningful").unwrap().notes, "");
        assert_eq!(catalog.profile("missing").unwrap().notes, "fallback");
    }

    #[test]
    fn wildcard_patterns_handle_question_and_character_class() {
        let keys = ["TS01a", "F5_x", "abbd"];
        let patterns = ["TS01?", "F5_[xy]", "ab?d", "absent*"].map(str::to_owned);
        assert_eq!(
            matched_patterns(&keys, &patterns),
            ["TS01?", "F5_[xy]", "ab?d"]
        );
    }
}
