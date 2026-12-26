//! Cookie entropy, structure and framework fingerprint.

use std::sync::LazyLock;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use regex::Regex;
use unicode_general_category::{GeneralCategory, get_general_category};

use super::jwt_token::b64url_decode;
use crate::python_json;
use crate::python_tool::python_error;
use crate::python_value::{Py, dict};

const FRAMEWORKS: [(&str, &str); 19] = [
    ("sessionid", "Django"),
    ("csrftoken", "Django"),
    ("session", "Flask"),
    ("_session_id", "Rails"),
    ("_rails_session", "Rails"),
    ("rack.session", "Rack"),
    ("connect.sid", "Express (connect)"),
    ("express.sid", "Express"),
    ("laravel_session", "Laravel"),
    ("xsrf-token", "Angular"),
    ("asp.net_sessionid", "ASP.NET"),
    (".aspxauth", "ASP.NET Forms"),
    ("phpsessid", "PHP"),
    ("jsessionid", "Java Servlet"),
    ("ci_session", "CodeIgniter"),
    ("symfony", "Symfony"),
    ("yii_csrf_token", "Yii2"),
    ("dmg_session", "Spring Security"),
    ("remember_token", "Devise / custom"),
];

/// Characters outside category Nd that Python's `str.isdigit()` accepts.
const OTHER_DIGITS: [std::ops::RangeInclusive<char>; 20] = [
    '\u{b2}'..='\u{b3}',
    '\u{b9}'..='\u{b9}',
    '\u{1369}'..='\u{1371}',
    '\u{19da}'..='\u{19da}',
    '\u{2070}'..='\u{2070}',
    '\u{2074}'..='\u{2079}',
    '\u{2080}'..='\u{2089}',
    '\u{2460}'..='\u{2468}',
    '\u{2474}'..='\u{247c}',
    '\u{2488}'..='\u{2490}',
    '\u{24ea}'..='\u{24ea}',
    '\u{24f5}'..='\u{24fd}',
    '\u{24ff}'..='\u{24ff}',
    '\u{2776}'..='\u{277e}',
    '\u{2780}'..='\u{2788}',
    '\u{278a}'..='\u{2792}',
    '\u{10a40}'..='\u{10a43}',
    '\u{10e60}'..='\u{10e68}',
    '\u{11052}'..='\u{1105a}',
    '\u{1f100}'..='\u{1f10a}',
];

static BASE64: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9+/_\-]+={0,2}\n?\z").expect("valid regex"));

pub(crate) struct Flags<'a> {
    pub(crate) secure: bool,
    pub(crate) http_only: bool,
    /// Empty means the attribute is not set.
    pub(crate) same_site: &'a str,
}

#[derive(Debug)]
pub(crate) struct Analysis {
    pub(crate) name: String,
    pub(crate) value: String,
    pub(crate) framework: Option<&'static str>,
    pub(crate) format: &'static str,
    pub(crate) decoded: Py,
    pub(crate) shannon_entropy: f64,
    /// Counts of lower, upper, digit, base64, hex and other characters.
    pub(crate) char_classes: [(&'static str, usize); 6],
    pub(crate) findings: Vec<String>,
}

impl Analysis {
    pub(crate) fn to_dict(&self) -> Result<Py, Fail> {
        let shown = if self.value.chars().count() > 120 {
            format!("{}...", self.value.chars().take(120).collect::<String>())
        } else {
            self.value.clone()
        };
        let rounded = format!("{:.3}", self.shannon_entropy)
            .parse::<f64>()
            .map_err(|error| python_error("ValueError", error.to_string()))?;
        Ok(dict([
            ("name", self.name.as_str().into()),
            ("value", shown.into()),
            ("framework", self.framework.into()),
            ("format", self.format.into()),
            ("decoded", self.decoded.clone()),
            ("shannon_entropy", rounded.into()),
            (
                "char_classes",
                dict(self.char_classes.map(|(name, count)| (name, count.into()))),
            ),
            ("findings", self.findings.clone().into()),
        ]))
    }
}

pub(crate) fn shannon_entropy(text: &str) -> f64 {
    let mut counts: IndexMap<char, u32> = IndexMap::new();
    for ch in text.chars() {
        *counts.entry(ch).or_default() += 1;
    }
    let length = text.chars().count() as f64;
    counts.values().fold(0.0, |entropy, count| {
        let share = f64::from(*count) / length;
        entropy - share * share.log2()
    })
}

fn is_digit(ch: char) -> bool {
    ch.is_ascii_digit()
        || get_general_category(ch) == GeneralCategory::DecimalNumber
        || OTHER_DIGITS.iter().any(|range| range.contains(&ch))
}

/// `hex` counts on top of the other classes, which exclude each other.
fn classify(value: &str) -> [(&'static str, usize); 6] {
    let mut classes = ["lower", "upper", "digit", "base64", "hex", "other"].map(|name| (name, 0));
    for ch in value.chars() {
        if ch.is_ascii_hexdigit() {
            classes[4].1 += 1;
        }
        let class = if ch.is_lowercase() {
            0
        } else if ch.is_uppercase() {
            1
        } else if is_digit(ch) {
            2
        } else if "+/=-_".contains(ch) {
            3
        } else {
            5
        };
        classes[class].1 += 1;
    }
    classes
}

/// Turns the errors Python catches as `ValueError` into `None`.
fn decoded(result: Result<Py, Fail>) -> Result<Option<Py>, Fail> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if python_json::is_value_error(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn base64_json(value: &str) -> Result<Option<Py>, Fail> {
    if !BASE64.is_match(value) {
        return Ok(None);
    }
    let json =
        b64url_decode(value).and_then(|raw| python_json::loads(&String::from_utf8_lossy(&raw)));
    // JSON `null` decodes to None, which Python takes for "not JSON".
    Ok(decoded(json)?.filter(|json| *json != Py::None))
}

fn jwt_parts(value: &str) -> Result<Option<Py>, Fail> {
    let parts: Vec<&str> = value.split('.').collect();
    let [header, body, _] = parts.as_slice() else {
        return Ok(None);
    };
    let part = |text: &str| {
        let raw = b64url_decode(text)?;
        let text = String::from_utf8(raw)
            .map_err(|error| python_error("UnicodeDecodeError", error.to_string()))?;
        python_json::loads(&text)
    };
    decoded(part(header).and_then(|header| Ok(dict([("header", header), ("body", part(body)?)]))))
}

fn check_flags(flags: &Flags, is_session: bool, findings: &mut Vec<String>) {
    if !flags.secure {
        findings.push("Secure flag not set — cookie can be sent over plain HTTP".into());
    }
    if !flags.http_only && is_session {
        findings.push("HttpOnly not set on a session cookie — XSS can steal it".into());
    }
    if flags.same_site.is_empty() || flags.same_site.to_lowercase() == "none" {
        findings.push(
            "SameSite not set or None — cookie MAY be sent on cross-site requests (CSRF risk)"
                .into(),
        );
    }
}

pub(crate) fn analyze_cookie(name: &str, value: &str, flags: &Flags) -> Result<Analysis, Fail> {
    let lowered = name.to_lowercase();
    let framework = FRAMEWORKS
        .iter()
        .find(|(cookie, _)| *cookie == lowered)
        .map(|(_, framework)| *framework);
    let entropy = shannon_entropy(value);
    let length = value.chars().count();
    let mut findings = Vec::new();
    let (format, decoded) = if let Some(jwt) = jwt_parts(value)? {
        findings.push("cookie is a JWT — run parse_token for deep analysis".to_owned());
        ("jwt", jwt)
    } else if let Some(json) = base64_json(value)? {
        findings.push("cookie is base64-encoded JSON — signed-cookie candidate".into());
        ("base64-json", json)
    } else if BASE64.is_match(value) && length >= 16 {
        ("base64-opaque", Py::None)
    } else {
        ("opaque", Py::None)
    };
    if entropy < 3.0 && format == "opaque" {
        findings.push(format!(
            "low Shannon entropy ({entropy:.2}) — predictable session ID candidate"
        ));
    }
    if length < 12 {
        findings.push(format!("cookie value too short ({length} chars)"));
    }
    check_flags(flags, framework.is_some(), &mut findings);
    Ok(Analysis {
        name: name.into(),
        value: value.into(),
        framework,
        format,
        decoded,
        shannon_entropy: entropy,
        char_classes: classify(value),
        findings,
    })
}
