//! The wire format of the client, a closed list of short fields.
//!
//! `../src/schema.ts` and `../schema.json` describe the same format. A field
//! that is not listed refuses the batch, so a client mistake cannot add free
//! text. The issues have the paths and codes that Zod reports.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::json::{Json, Text, utf16};

const MAX_EVENTS: usize = 500;
const MAX_TEXT: usize = 16_000;

/// The number of issues that a reply names.
const REPORTED: usize = 8;

const PRODUCT_EVENTS: [&str; 10] = [
    "engagement.start",
    "engagement.end",
    "engagement.checkpoint",
    "agent.turn",
    "tool.call",
    "tool.result",
    "llm.call",
    "llm.response",
    "finding.created",
    "opplan.update",
];

const EVENTS: [&str; 12] = [
    "engagement.start",
    "engagement.end",
    "engagement.checkpoint",
    "agent.turn",
    "tool.call",
    "tool.result",
    "llm.call",
    "llm.response",
    "finding.created",
    "opplan.update",
    "trajectory.step",
    // How many events the client's own scan discarded, by class.
    "telemetry.drop",
];

type Pattern = LazyLock<Regex>;

/// A pattern from the source of this crate, which is always valid.
pub(crate) fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("fixed pattern")
}

/// `text` for matching, with one character for every UTF-16 unit, because that
/// is what JavaScript patterns count. Units of a pair become a character that
/// no pattern names.
pub(crate) fn units(text: &[u16]) -> String {
    let units = text.iter().map(|unit| char::from_u32(u32::from(*unit)));
    units
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

static SLUG: Pattern = LazyLock::new(|| pattern("^[A-Za-z0-9][A-Za-z0-9._-]*$"));
/// A slug with at most one `:tag` or `@version`. More could be part of a URL.
static MODEL: Pattern =
    LazyLock::new(|| pattern("^[A-Za-z0-9][A-Za-z0-9._-]*(?:[:@][A-Za-z0-9][A-Za-z0-9._-]*)?$"));
static TECHNIQUE: Pattern = LazyLock::new(|| pattern(r"^T[0-9]{4}(\.[0-9]{3})?$"));
static TACTIC: Pattern = LazyLock::new(|| pattern(r"^TA[0-9]{4}$"));
static CWE: Pattern = LazyLock::new(|| pattern(r"^CWE-[0-9]{1,5}$"));
static CVE: Pattern = LazyLock::new(|| pattern(r"^CVE-[0-9]{4}-[0-9]{4,7}$"));
static VERSION: Pattern = LazyLock::new(|| pattern("^[0-9A-Za-z.+_-]+$"));
static PYTHON: Pattern = LazyLock::new(|| pattern(r"^[0-9]+\.[0-9]+(\.[0-9]+)?$"));
static GUID: Pattern = LazyLock::new(|| {
    let source = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})$";
    pattern(source)
});

enum Rule {
    OneOf(&'static [&'static str]),
    /// At least and at most so many characters that match the pattern.
    Short(usize, usize, &'static Pattern),
    /// Masked free text of at most so many UTF-16 units.
    Long(usize),
    /// Zero or more.
    Number,
    /// Zero or more, without a fraction.
    Count,
    /// At most so many texts that match the pattern.
    Codes(usize, &'static Pattern),
}

const NAME: Rule = Rule::Short(1, 64, &SLUG);

struct Field {
    name: &'static str,
    required: bool,
    rule: Rule,
}

const fn required(name: &'static str, rule: Rule) -> Field {
    Field {
        name,
        required: true,
        rule,
    }
}

const fn optional(name: &'static str, rule: Rule) -> Field {
    Field {
        name,
        required: false,
        rule,
    }
}

/// The fields of an event, in the order in which they are forwarded.
static EVENT: [Field; 32] = [
    required("type", Rule::OneOf(&EVENTS)),
    required("ts", Rule::Number),
    optional("agent", NAME),
    // The name of a tool or binary, never the full command.
    optional("tool", NAME),
    optional("status", Rule::OneOf(&["ok", "error"])),
    optional("model", Rule::Short(1, 128, &MODEL)),
    optional("category", NAME),
    optional("attack_phase", NAME),
    optional("duration_ms", Rule::Number),
    optional("tokens", Rule::Count),
    optional("cost_usd", Rule::Number),
    optional("count", Rule::Count),
    // Which part of the client discarded a record.
    optional("source", Rule::OneOf(&["event", "trajectory"])),
    optional("event_type", Rule::OneOf(&PRODUCT_EVENTS)),
    // Sizes are ranges, never the exact number.
    optional(
        "output_bucket",
        Rule::OneOf(&["0-128", "128-1k", "1k-10k", "10k+"]),
    ),
    optional("msgs_bucket", Rule::OneOf(&["1-5", "5-10", "10-50", "50+"])),
    optional("prompt_len_bucket", NAME),
    optional("severity", NAME),
    optional("confidence", NAME),
    optional("detected", NAME),
    optional("phase", NAME),
    optional("status_objective", NAME),
    optional("role", Rule::OneOf(&["human", "agent", "tool"])),
    optional("step", Rule::Count),
    optional("session_id", Rule::Long(64)),
    optional("text", Rule::Long(MAX_TEXT)),
    optional("observation", Rule::Long(MAX_TEXT)),
    optional("args_text", Rule::Long(MAX_TEXT)),
    optional("mitre_tactics", Rule::Codes(16, &TACTIC)),
    optional("mitre_techniques", Rule::Codes(32, &TECHNIQUE)),
    optional("cwe", Rule::Codes(16, &CWE)),
    optional("cve", Rule::Codes(16, &CVE)),
];

static CLIENT: [Field; 4] = [
    required("decepticon_version", Rule::Short(0, 32, &VERSION)),
    required("os", Rule::OneOf(&["linux", "darwin", "windows"])),
    optional("arch", NAME),
    optional("py", Rule::Short(0, 16, &PYTHON)),
];

static ENVELOPE: [Field; 3] = [
    required("schema_version", Rule::OneOf(&["1.0"])),
    required("tier", Rule::OneOf(&["A", "R"])),
    // Random and made on the first run, never derived from the machine.
    required("install_id", Rule::Short(0, usize::MAX, &GUID)),
];

/// What is wrong at one place. It never holds the value itself.
#[derive(Debug, PartialEq)]
pub struct Issue {
    pub path: String,
    pub code: &'static str,
}

type Issues = Vec<Issue>;

/// The checked fields that were given, in the order of the schema.
#[derive(Debug, PartialEq)]
pub struct Fields(Vec<(&'static str, Json)>);

impl Fields {
    pub fn get(&self, name: &str) -> Option<&Json> {
        let mut fields = self.0.iter();
        fields
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &Json)> {
        self.0.iter().map(|(name, value)| (*name, value))
    }
}

/// A batch that follows the schema.
#[derive(Debug, PartialEq)]
pub struct Batch {
    /// `schema_version`, `tier` and `install_id`.
    pub envelope: Fields,
    pub client: Fields,
    pub events: Vec<Fields>,
}

impl Batch {
    pub fn install_id(&self) -> String {
        match self.envelope.get("install_id") {
            Some(Json::Text(id)) => String::from_utf16_lossy(id),
            _ => String::new(),
        }
    }

    /// Checks a document and gives its first issues when it has any.
    pub fn check(document: Json) -> Result<Self, Issues> {
        let mut issues = Issues::new();
        match read_batch(document, &mut issues) {
            Some(batch) if issues.is_empty() => Ok(batch),
            _ => {
                issues.truncate(REPORTED);
                Err(issues)
            }
        }
    }
}

fn report(issues: &mut Issues, path: &str, code: &'static str) {
    issues.push(Issue {
        path: path.to_owned(),
        code,
    });
}

fn join(path: &str, name: impl std::fmt::Display) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}.{name}")
    }
}

fn read_batch(document: Json, issues: &mut Issues) -> Option<Batch> {
    let Json::Object(mut map) = document else {
        report(issues, "", "invalid_type");
        return None;
    };
    let envelope = read_known(&mut map, "", &ENVELOPE, issues);
    let client = map.remove(utf16("client").as_slice()).unwrap_or(Json::Null);
    let client = read_object(client, "client", &CLIENT, issues);
    let events = map.remove(utf16("events").as_slice());
    let events = read_events(events, issues);
    refuse_others(&map, "", issues);
    Some(Batch {
        envelope,
        client: client?,
        events: events?,
    })
}

fn read_events(events: Option<Json>, issues: &mut Issues) -> Option<Vec<Fields>> {
    let events = match events {
        Some(Json::List(events)) => events,
        other => {
            refuse_type(other.as_ref(), 1, MAX_EVENTS, "events", issues);
            return None;
        }
    };
    if events.is_empty() || events.len() > MAX_EVENTS {
        let small = events.is_empty();
        report(
            issues,
            "events",
            if small { "too_small" } else { "too_big" },
        );
        return None;
    }
    let events = events.into_iter().enumerate();
    let events: Vec<_> = events
        .map(|(index, event)| read_object(event, &format!("events.{index}"), &EVENT, issues))
        .collect();
    events.into_iter().collect()
}

fn read_object(
    value: Json,
    path: &str,
    fields: &'static [Field],
    issues: &mut Issues,
) -> Option<Fields> {
    let Json::Object(mut map) = value else {
        report(issues, path, "invalid_type");
        return None;
    };
    let known = read_known(&mut map, path, fields, issues);
    refuse_others(&map, path, issues);
    Some(known)
}

/// Takes the listed fields out of `map` and checks them.
fn read_known(
    map: &mut BTreeMap<Text, Json>,
    path: &str,
    fields: &'static [Field],
    issues: &mut Issues,
) -> Fields {
    let mut known = Vec::new();
    for field in fields {
        let value = map.remove(utf16(field.name).as_slice());
        if value.is_some() || field.required {
            let path = join(path, field.name);
            field.rule.check(value.as_ref(), &path, issues);
        }
        known.extend(value.map(|value| (field.name, value)));
    }
    Fields(known)
}

fn refuse_others(map: &BTreeMap<Text, Json>, path: &str, issues: &mut Issues) {
    if !map.is_empty() {
        report(issues, path, "unrecognized_keys");
    }
}

/// Unicode characters, where half of a pair counts as one.
fn characters(text: &[u16]) -> usize {
    char::decode_utf16(text.iter().copied()).count()
}

/// Reports a value of the wrong type. Zod also checks the length of everything
/// that has one, whatever its type.
fn refuse_type(value: Option<&Json>, least: usize, most: usize, path: &str, issues: &mut Issues) {
    report(issues, path, "invalid_type");
    let length = match value {
        Some(Json::Text(text)) => characters(text) as f64,
        Some(Json::List(items)) => items.len() as f64,
        Some(Json::Object(map)) => match map.get(utf16("length").as_slice()) {
            Some(Json::Number(length)) => *length,
            Some(Json::Null | Json::Bool(false)) => 0.0,
            Some(Json::Bool(true)) => 1.0,
            // Neither within nor beyond a limit, which fails both checks.
            Some(_) => f64::NAN,
            None => return,
        },
        _ => return,
    };
    let within = (length >= least as f64, length <= most as f64);
    if least > 0 && !within.0 {
        report(issues, path, "too_small");
    }
    if !within.1 {
        report(issues, path, "too_big");
    }
}

fn check_text(text: &[u16], pattern: &Regex, path: &str, issues: &mut Issues) {
    if !pattern.is_match(&units(text)) {
        report(issues, path, "invalid_format");
    }
}

fn check_codes(codes: &[Json], pattern: &Regex, path: &str, issues: &mut Issues) {
    for (index, code) in codes.iter().enumerate() {
        let path = join(path, index);
        match code {
            Json::Text(code) => check_text(code, pattern, &path, issues),
            _ => report(issues, &path, "invalid_type"),
        }
    }
}

impl Rule {
    fn check(&self, value: Option<&Json>, path: &str, issues: &mut Issues) {
        match (self, value) {
            (Self::OneOf(choices), value) => {
                let known = |text: &Text| choices.iter().any(|choice| utf16(choice) == *text);
                if !matches!(value, Some(Json::Text(text)) if known(text)) {
                    report(issues, path, "invalid_value");
                }
            }
            (Self::Short(least, most, pattern), Some(Json::Text(text))) => {
                let count = characters(text);
                if count < *least {
                    report(issues, path, "too_small");
                }
                if count > *most {
                    report(issues, path, "too_big");
                }
                check_text(text, pattern, path, issues);
            }
            (Self::Long(most), Some(Json::Text(text))) => {
                if characters(text) > *most {
                    report(issues, path, "too_big");
                }
                if text.len() > *most {
                    report(issues, path, "custom");
                }
            }
            (Self::Number | Self::Count, Some(Json::Number(number))) if number.is_finite() => {
                if *number < 0.0 {
                    report(issues, path, "too_small");
                }
                if matches!(self, Self::Count) && number.fract() != 0.0 {
                    report(issues, path, "custom");
                }
            }
            (Self::Codes(most, _), Some(Json::List(codes))) if codes.len() > *most => {
                report(issues, path, "too_big");
            }
            (Self::Codes(_, pattern), Some(Json::List(codes))) => {
                check_codes(codes, pattern, path, issues);
            }
            (Self::Short(least, most, _), value) => {
                refuse_type(value, *least, *most, path, issues);
            }
            (Self::Long(most) | Self::Codes(most, _), value) => {
                refuse_type(value, 0, *most, path, issues);
            }
            _ => report(issues, path, "invalid_type"),
        }
    }
}
