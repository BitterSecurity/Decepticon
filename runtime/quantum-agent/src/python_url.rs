//! Python's `urllib.parse`: URL splitting, joining, and query strings.

use std::net::{Ipv4Addr, Ipv6Addr};

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;

use crate::evidence::python_repr_str;
use crate::python_tool::python_error;

/// Characters whose NFKC form contains one of `/?#@:`; Python refuses them in a host.
const HOST_LOOKALIKES: &str = "\u{2047}\u{2048}\u{2049}\u{2100}\u{2101}\u{2105}\u{2106}\u{2a74}\u{fe13}\u{fe16}\u{fe55}\u{fe56}\u{fe5f}\u{fe6b}\u{ff03}\u{ff0f}\u{ff1a}\u{ff1f}\u{ff20}";

#[derive(Debug, Default)]
pub(crate) struct UrlParts {
    pub(crate) scheme: String,
    pub(crate) netloc: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) fragment: String,
}

fn value_error(message: &str) -> Fail {
    python_error("ValueError", message)
}

/// Python `urlsplit(url)`.
pub(crate) fn urlsplit(url: &str) -> Result<UrlParts, Fail> {
    let cleaned: String = url
        .trim_start_matches(|ch: char| ch <= ' ')
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
        .collect();
    let is_scheme = |text: &str| {
        text.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && text
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
    };
    let (scheme, rest) = match cleaned.split_once(':') {
        Some((scheme, rest)) if is_scheme(scheme) => (scheme.to_lowercase(), rest),
        _ => (String::new(), cleaned.as_str()),
    };
    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
        None => ("", rest),
    };
    check_netloc(netloc)?;
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Ok(UrlParts {
        scheme,
        netloc: netloc.into(),
        path: path.into(),
        query: query.into(),
        fragment: fragment.into(),
    })
}

fn check_netloc(netloc: &str) -> Result<(), Fail> {
    let invalid = || value_error("Invalid IPv6 URL");
    match (netloc.contains('['), netloc.contains(']')) {
        (false, false) => {}
        (true, true) => {
            let host = netloc.rsplit('@').next().unwrap_or(netloc);
            let bracketed = match host.split_once('[') {
                Some(("", bracketed)) => {
                    let (address, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                    if !port.is_empty() && !port.starts_with(':') {
                        return Err(invalid());
                    }
                    address
                }
                Some(_) => return Err(invalid()),
                None => host.split(':').next().unwrap_or(host),
            };
            check_bracketed_host(bracketed)?;
        }
        _ => return Err(invalid()),
    }
    if netloc.contains(|ch| HOST_LOOKALIKES.contains(ch)) {
        return Err(value_error(&format!(
            "netloc {} contains invalid characters under NFKC normalization",
            python_repr_str(netloc)
        )));
    }
    Ok(())
}

fn check_bracketed_host(host: &str) -> Result<(), Fail> {
    if let Some(future) = host.strip_prefix(['v', 'V']) {
        let valid = future.split_once('.').is_some_and(|(version, address)| {
            !version.is_empty()
                && version.bytes().all(|byte| byte.is_ascii_hexdigit())
                && !address.is_empty()
        });
        return if valid {
            Ok(())
        } else {
            Err(value_error("IPvFuture address is invalid"))
        };
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Err(value_error("An IPv4 address cannot be in brackets"));
    }
    let (address, zone) = match host.split_once('%') {
        Some((address, zone)) => (address, Some(zone)),
        None => (host, None),
    };
    if address.parse::<Ipv6Addr>().is_err()
        || zone.is_some_and(|zone| zone.is_empty() || zone.contains('%'))
    {
        return Err(value_error(&format!(
            "{} does not appear to be an IPv4 or IPv6 address",
            python_repr_str(host)
        )));
    }
    Ok(())
}

fn hex_value(byte: Option<&u8>) -> Option<u8> {
    byte.and_then(|byte| char::from(*byte).to_digit(16))
        .and_then(|digit| u8::try_from(digit).ok())
}

/// Python `unquote(text)`: bad escapes stay, bad UTF-8 becomes U+FFFD.
pub(crate) fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let pair = (
            hex_value(bytes.get(index + 1)),
            hex_value(bytes.get(index + 2)),
        );
        if let (b'%', (Some(high), Some(low))) = (bytes[index], pair) {
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Python `parse_qs(text, keep_blank_values=True)`.
pub(crate) fn parse_qs(text: &str) -> IndexMap<String, Vec<String>> {
    let mut params: IndexMap<String, Vec<String>> = IndexMap::new();
    for pair in text.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        params
            .entry(unquote(&name.replace('+', " ")))
            .or_default()
            .push(unquote(&value.replace('+', " ")));
    }
    params
}
