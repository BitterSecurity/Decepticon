//! Version numbers, ordered by the precedence rules of SemVer.

use std::cmp::Ordering;

pub(super) fn bare(version: &str) -> &str {
    version.strip_prefix('v').unwrap_or(version)
}

/// Whether `latest` is newer. A development build never is out of date.
pub fn compare_versions(current: &str, latest: &str) -> bool {
    let current = bare(current);
    if current.is_empty() || current == "dev" {
        return false;
    }
    compare_semver(current, bare(latest)) == Ordering::Less
}

pub(super) fn display_version(version: &str) -> String {
    let version = version.trim();
    if version.is_empty() || version == "dev" || version.starts_with('v') {
        return version.to_string();
    }
    format!("v{version}")
}

/// Build metadata does not count, and a prerelease comes before its release.
pub(super) fn compare_semver(a: &str, b: &str) -> Ordering {
    let (a, a_pre) = split_prerelease(a);
    let (b, b_pre) = split_prerelease(b);
    compare_numbers(a, b).then_with(|| match (a_pre, b_pre) {
        ("", "") => Ordering::Equal,
        ("", _) => Ordering::Greater,
        (_, "") => Ordering::Less,
        _ => compare_prerelease(a_pre, b_pre),
    })
}

fn split_prerelease(version: &str) -> (&str, &str) {
    let version = version.split_once('+').map_or(version, |(rest, _)| rest);
    version.split_once('-').unwrap_or((version, ""))
}

fn compare_numbers(a: &str, b: &str) -> Ordering {
    let numbers = |text: &str| {
        let mut parts = text.splitn(3, '.');
        [(); 3].map(|()| parts.next().map_or(0, leading_number))
    };
    numbers(a).cmp(&numbers(b))
}

/// The number that a text starts with, as Go's `Sscanf` reads it, or 0.
fn leading_number(text: &str) -> i64 {
    let text = text.trim_start();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let sign = text.len() - digits.len();
    text[..sign + end].parse().unwrap_or(0)
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('.'), b.split('.'));
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) => compare_identifiers(a, b),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Numbers compare by value and come before other identifiers.
fn compare_identifiers(a: &str, b: &str) -> Ordering {
    match (whole_number(a), whole_number(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

/// A number that is too large wraps around, as in Go.
fn whole_number(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    text.bytes().try_fold(0_i64, |number, byte| {
        let digit = byte.is_ascii_digit().then(|| i64::from(byte - b'0'))?;
        Some(number.wrapping_mul(10).wrapping_add(digit))
    })
}
