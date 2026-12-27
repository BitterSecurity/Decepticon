use std::collections::HashMap;

use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KnownKind {
    Host,
    Org,
    Cred,
}

impl KnownKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Host => "HOST",
            Self::Org => "ORG",
            Self::Cred => "CRED",
        }
    }

    fn case_sensitive(self) -> bool {
        matches!(self, Self::Cred)
    }
}

struct Detector {
    ptype: &'static str,
    detect: fn(&str) -> Vec<(usize, usize, String)>,
}

pub struct Redactor {
    map: HashMap<String, String>,
    counters: HashMap<String, u32>,
    known: Vec<(String, KnownKind)>,
}

fn regex_hits(pattern: &Regex, text: &str) -> Vec<(usize, usize, String)> {
    pattern
        .find_iter(text)
        .map(|hit| (hit.start(), hit.end(), hit.as_str().to_owned()))
        .collect()
}

fn fancy_hits(pattern: &FancyRegex, text: &str) -> Vec<(usize, usize, String)> {
    pattern
        .find_iter(text)
        .filter_map(Result::ok)
        .map(|hit| (hit.start(), hit.end(), hit.as_str().to_owned()))
        .collect()
}

fn group_hits(pattern: &Regex, text: &str) -> Vec<(usize, usize, String)> {
    pattern
        .captures_iter(text)
        .filter_map(|caps| {
            let group = caps.get(1)?;
            Some((group.start(), group.end(), group.as_str().to_owned()))
        })
        .collect()
}

fn key_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?s)-----BEGIN (?:[A-Z ]+ )?PRIVATE KEY-----.*?-----END (?:[A-Z ]+ )?PRIVATE KEY-----",
        )
        .expect("key")
    });
    regex_hits(&PATTERN, text)
}

fn jwt_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\b").expect("jwt")
    });
    regex_hits(&PATTERN, text)
}

fn aws_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("aws"));
    regex_hits(&PATTERN, text)
}

fn cred_at_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b[\w.-]+:[^\s:@/]{3,}@[\w.-]+").expect("cred at")
    });
    regex_hits(&PATTERN, text)
}

fn cred_special_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b[\w.-]+:[^\s:@/]*[!@#$%^&*+=][^\s:@/]*").expect("cred special")
    });
    regex_hits(&PATTERN, text)
}

fn cred_secret_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r#"(?i)(?:password|passwd|pwd|pass|senha|contrase\w+|пароль|secret|token|api[_-]?key)["']?\s*(?:[:=]|\s+(?:is|es|la|là)\s+)\s*["']?([^\s,;"']{3,64})"#,
        )
        .expect("cred secret")
    });
    group_hits(&PATTERN, text)
}

fn cred_user_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)(?:login|username|user)[:=]([^\s,;"']{3,64})"#).expect("cred user")
    });
    group_hits(&PATTERN, text)
}

fn cred_pw_flag_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<FancyRegex> = std::sync::LazyLock::new(|| {
        FancyRegex::new(
            r#"(?i)(?:^|\s)--?(?:p|pw|pass|passwd|password)[=\s]+['"]?(?![\d,\-]+(?:\s|$|['"]))([^\s'"]{3,64})"#,
        )
        .expect("pw flag")
    });
    PATTERN
        .captures_iter(text)
        .filter_map(Result::ok)
        .filter_map(|caps| {
            let group = caps.get(1)?;
            Some((group.start(), group.end(), group.as_str().to_owned()))
        })
        .collect()
}

fn cred_userpass_flag_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|\s)--?(?:u|user|username)[=\s]+['"]?([^\s'":]{1,64}:[^\s'"]{1,64})"#)
            .expect("userpass flag")
    });
    group_hits(&PATTERN, text)
}

fn ip_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b")
            .expect("ip")
    });
    regex_hits(&PATTERN, text)
}

fn ip_glued_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<FancyRegex> = std::sync::LazyLock::new(|| {
        FancyRegex::new(
            r"(?<![\d.])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?![\d.])",
        )
        .expect("ip glued")
    });
    fancy_hits(&PATTERN, text)
}

fn blob_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\b[A-Za-z0-9+/]{40,}={0,2}\b").expect("blob"));
    regex_hits(&PATTERN, text)
}

fn ip6_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"\b(?:[A-Fa-f0-9]{1,4}:){3,7}[A-Fa-f0-9]{1,4}\b|\b(?:[A-Fa-f0-9]{1,4}:){1,7}:\b",
        )
        .expect("ip6")
    });
    regex_hits(&PATTERN, text)
}

fn mac_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}\b").expect("mac")
    });
    regex_hits(&PATTERN, text)
}

fn url_hits(text: &str) -> Vec<(usize, usize, String)> {
    // `]` belongs to an IPv6 host; stopping there would leave the port and path.
    static PATTERN: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r#"(?i)\bhttps?://[^\s)"'<>]+"#).expect("url"));
    regex_hits(&PATTERN, text)
}

fn email_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").expect("email")
    });
    regex_hits(&PATTERN, text)
}

fn unlabeled_secret_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"\b(?:[A-Za-z0-9]*[A-Z][A-Za-z0-9]*[a-z][A-Za-z0-9]*\d|[A-Za-z0-9]*[A-Z][A-Za-z0-9]*\d[A-Za-z0-9]*[a-z]|[A-Za-z0-9]*[a-z][A-Za-z0-9]*[A-Z][A-Za-z0-9]*\d|[A-Za-z0-9]*[a-z][A-Za-z0-9]*\d[A-Za-z0-9]*[A-Z]|[A-Za-z0-9]*\d[A-Za-z0-9]*[A-Z][A-Za-z0-9]*[a-z]|[A-Za-z0-9]*\d[A-Za-z0-9]*[a-z][A-Za-z0-9]*[A-Z])[A-Za-z0-9]*\b")
            .expect("unlabeled secret")
    });
    regex_hits(&PATTERN, text)
        .into_iter()
        .filter(|(_, _, value)| value.len() >= 8 && value.len() <= 64)
        .collect()
}

fn domain_hits(text: &str) -> Vec<(usize, usize, String)> {
    static PATTERN: std::sync::LazyLock<FancyRegex> = std::sync::LazyLock::new(|| {
        FancyRegex::new(r"(?i)\b(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,}\b(?!\()")
            .expect("domain")
    });
    fancy_hits(&PATTERN, text)
}

fn detectors() -> [Detector; 18] {
    [
        Detector {
            ptype: "KEY",
            detect: key_hits,
        },
        Detector {
            ptype: "JWT",
            detect: jwt_hits,
        },
        Detector {
            ptype: "AWSKEY",
            detect: aws_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_at_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_special_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_secret_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_user_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_pw_flag_hits,
        },
        Detector {
            ptype: "CRED",
            detect: cred_userpass_flag_hits,
        },
        Detector {
            ptype: "CRED",
            detect: unlabeled_secret_hits,
        },
        Detector {
            ptype: "IP",
            detect: ip_glued_hits,
        },
        Detector {
            ptype: "IP",
            detect: ip_hits,
        },
        Detector {
            ptype: "BLOB",
            detect: blob_hits,
        },
        Detector {
            ptype: "IP6",
            detect: ip6_hits,
        },
        Detector {
            ptype: "MAC",
            detect: mac_hits,
        },
        Detector {
            ptype: "URL",
            detect: url_hits,
        },
        Detector {
            ptype: "EMAIL",
            detect: email_hits,
        },
        Detector {
            ptype: "DOMAIN",
            detect: domain_hits,
        },
    ]
}

fn priority(ptype: &str) -> u8 {
    match ptype {
        "ORG" | "HOST" => 0,
        "KEY" | "JWT" | "AWSKEY" => 1,
        "CRED" => 2,
        "BLOB" => 3,
        _ => 5,
    }
}

impl Redactor {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            counters: HashMap::new(),
            known: Vec::new(),
        }
    }

    pub fn add_known(&mut self, targets: &[String], kind: KnownKind) {
        for target in targets {
            if target.is_empty() {
                continue;
            }
            if !self
                .known
                .iter()
                .any(|(existing, existing_kind)| existing == target && *existing_kind == kind)
            {
                self.known.push((target.clone(), kind));
            }
        }
        self.known
            .sort_by_key(|left| std::cmp::Reverse(left.0.len()));
    }

    fn placeholder(&mut self, value: &str, ptype: &str) -> String {
        if let Some(existing) = self.map.get(value) {
            return existing.clone();
        }
        let next = self.counters.get(ptype).copied().unwrap_or(0) + 1;
        self.counters.insert(ptype.to_owned(), next);
        let token = format!("<{ptype}_{next}>");
        self.map.insert(value.to_owned(), token.clone());
        token
    }

    pub fn redact(&mut self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut spans: Vec<(usize, usize, String, String)> = Vec::new();
        for (target, kind) in &self.known {
            if kind.case_sensitive() {
                for (start, _) in text.match_indices(target) {
                    spans.push((
                        start,
                        start + target.len(),
                        kind.as_str().to_owned(),
                        target.clone(),
                    ));
                }
                continue;
            }
            let pattern = Regex::new(&format!("(?i){}", regex::escape(target))).expect("known");
            for hit in pattern.find_iter(text) {
                spans.push((
                    hit.start(),
                    hit.end(),
                    kind.as_str().to_owned(),
                    hit.as_str().to_owned(),
                ));
            }
        }
        for detector in detectors() {
            for (start, end, value) in (detector.detect)(text) {
                spans.push((start, end, detector.ptype.to_owned(), value));
            }
        }
        if spans.is_empty() {
            return text.to_owned();
        }
        spans.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then((right.1 - right.0).cmp(&(left.1 - left.0)))
                .then(priority(&left.2).cmp(&priority(&right.2)))
        });
        let mut chosen = Vec::new();
        let mut last_end = 0usize;
        let mut started = false;
        for span in spans {
            if !started || span.0 >= last_end {
                last_end = span.1;
                started = true;
                chosen.push(span);
            }
        }
        for (_, _, ptype, value) in &chosen {
            self.placeholder(value, ptype);
        }
        let remembered: Vec<String> = chosen
            .iter()
            .filter(|(_, _, ptype, value)| ptype == "CRED" && value.len() >= 3)
            .map(|(_, _, _, value)| value.clone())
            .collect();
        if !remembered.is_empty() {
            self.add_known(&remembered, KnownKind::Cred);
        }
        let mut out = text.to_owned();
        for (start, end, ptype, value) in chosen.into_iter().rev() {
            let token = self.placeholder(&value, &ptype);
            out.replace_range(start..end, &token);
        }
        out
    }

    pub fn redact_obj(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.redact_obj(item)).collect())
            }
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, item)| (key.clone(), self.redact_obj(item)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}
