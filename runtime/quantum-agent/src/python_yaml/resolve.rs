//! The value of a plain scalar, by the YAML 1.1 rules of PyYAML's `SafeLoader`.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Number, Value};

use super::node::Node;
use crate::python_value::python_float;

fn whole(pattern: &str) -> Regex {
    Regex::new(&format!("^(?:{pattern})$")).expect("fixed pattern")
}

static BOOL: LazyLock<Regex> = LazyLock::new(|| {
    whole("yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF")
});
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)",
    )
});
static INT: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        "[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+",
    )
});
static SPECIAL: LazyLock<Regex> = LazyLock::new(|| whole("<<|="));
static NULL: LazyLock<Regex> = LazyLock::new(|| whole("~|null|Null|NULL|"));
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?",
    )
});
static TIMESTAMP_PARTS: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})(?:(?:[Tt]|[ \t]+)([0-9]{1,2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]*))?(?:[ \t]*(?:Z|([-+])([0-9]{1,2})(?::([0-9]{2}))?))?)?",
    )
});

/// Whether PyYAML reads the plain scalar `text` as something other than text.
pub(super) fn is_not_text(text: &str) -> bool {
    [&BOOL, &FLOAT, &INT, &SPECIAL, &NULL, &TIMESTAMP]
        .iter()
        .any(|pattern| pattern.is_match(text))
}

/// The value of a plain scalar without a tag, or why PyYAML refuses it.
pub(super) fn resolve(text: &str) -> Result<Node, String> {
    if BOOL.is_match(text) {
        let on = matches!(text.to_lowercase().as_str(), "yes" | "true" | "on");
        return Ok(Node::Scalar(Value::Bool(on)));
    }
    if FLOAT.is_match(text) {
        return Ok(float(text));
    }
    if INT.is_match(text) {
        return integer(text);
    }
    if NULL.is_match(text) {
        return Ok(Node::Scalar(Value::Null));
    }
    if TIMESTAMP.is_match(text) {
        return timestamp(text);
    }
    if SPECIAL.is_match(text) {
        return Err(format!("could not determine a constructor for {text:?}"));
    }
    Ok(Node::text(text))
}

/// Splits off the sign and removes the underscores.
fn unsigned(text: &str) -> (bool, String) {
    let text = text.replace('_', "");
    let digits = text.trim_start_matches(['-', '+']);
    (text.starts_with('-'), digits.to_owned())
}

fn float(text: &str) -> Node {
    let (negative, digits) = unsigned(&text.to_lowercase());
    let number = |part: &str| part.parse::<f64>().unwrap_or(f64::NAN);
    let value = match digits.as_str() {
        ".inf" => f64::INFINITY,
        ".nan" => f64::NAN,
        // Base 60, for example `1:30.5`.
        digits => digits
            .split(':')
            .fold(0.0, |total, part| total * 60.0 + number(part)),
    };
    let value = if negative { -value } else { value };
    let yaml = if value.is_nan() {
        ".nan".into()
    } else if value.is_infinite() {
        if negative { "-.inf" } else { ".inf" }.into()
    } else {
        float_text(&python_float(value))
    };
    Node::Plain {
        yaml,
        type_name: "float",
    }
}

/// Adds the fraction that YAML 1.1 floats need before an exponent.
pub(super) fn float_text(number: &str) -> String {
    if number.contains('.') {
        return number.to_owned();
    }
    number.replacen('e', ".0e", 1)
}

fn integer(text: &str) -> Result<Node, String> {
    let (negative, digits) = unsigned(text);
    let radix = |digits: &str, radix| u128::from_str_radix(digits, radix).ok();
    let value = if let Some(digits) = digits.strip_prefix("0b") {
        radix(digits, 2).map(|value| value.to_string())
    } else if let Some(digits) = digits.strip_prefix("0x") {
        radix(digits, 16).map(|value| value.to_string())
    } else if digits.starts_with('0') {
        radix(&digits, 8).map(|value| value.to_string())
    } else if digits.contains(':') {
        digits
            .split(':')
            .try_fold(0u128, |total, part| {
                total.checked_mul(60)?.checked_add(part.parse().ok()?)
            })
            .map(|value| value.to_string())
    } else {
        Some(digits)
    };
    let value = value.ok_or_else(|| format!("cannot read the integer {text:?}"))?;
    let sign = if negative && value != "0" { "-" } else { "" };
    let number: Number = serde_json::from_str(&format!("{sign}{value}"))
        .map_err(|error| format!("cannot read the integer {text:?}: {error}"))?;
    Ok(Node::Scalar(Value::Number(number)))
}

/// `datetime.date` or `datetime.datetime`, written as Python's `isoformat(" ")`.
fn timestamp(text: &str) -> Result<Node, String> {
    let invalid = || format!("cannot read the date {text:?}");
    let parts = TIMESTAMP_PARTS.captures(text).ok_or_else(invalid)?;
    let number = |index: usize| -> u32 {
        let part = parts.get(index).map_or("0", |part| part.as_str());
        part.parse().unwrap_or(0)
    };
    let year = i32::try_from(number(1)).map_err(|_| invalid())?;
    let date = chrono::NaiveDate::from_ymd_opt(year, number(2), number(3));
    let date = date.filter(|_| year > 0).ok_or_else(invalid)?;
    if parts.get(4).is_none() {
        return Ok(Node::Plain {
            yaml: format!("{year:04}-{:02}-{:02}", number(2), number(3)),
            type_name: "datetime.date",
        });
    }
    let fraction: String = parts
        .get(7)
        .map_or("", |part| part.as_str())
        .chars()
        .chain("000000".chars())
        .take(6)
        .collect();
    let micros: u32 = fraction.parse().map_err(|_| invalid())?;
    let time = date
        .and_hms_micro_opt(number(4), number(5), number(6), micros)
        .ok_or_else(invalid)?;
    let mut yaml = time.format("%Y-%m-%d %H:%M:%S").to_string();
    if micros > 0 {
        yaml.push_str(&format!(".{fraction}"));
    }
    if let Some(sign) = parts.get(8) {
        let minutes = number(9) * 60 + number(10);
        if minutes >= 24 * 60 {
            return Err(invalid());
        }
        let sign = if minutes == 0 { "+" } else { sign.as_str() };
        yaml.push_str(&format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60));
    } else if text.ends_with('Z') {
        yaml.push_str("+00:00");
    }
    Ok(Node::Plain {
        yaml,
        type_name: "datetime.datetime",
    })
}
