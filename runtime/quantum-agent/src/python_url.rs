//! URL handling with the results of Python's `urllib.parse` and httpx.

use std::net::{Ipv4Addr, Ipv6Addr};

use quantum_agent_harness::prelude::Fail;

use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

/// Characters whose NFKC form contains one of `/?#@:`; Python refuses them in a host.
const HOST_LOOKALIKES: &str = "\u{2047}\u{2048}\u{2049}\u{2100}\u{2101}\u{2105}\u{2106}\u{2a74}\u{fe13}\u{fe16}\u{fe55}\u{fe56}\u{fe5f}\u{fe6b}\u{ff03}\u{ff0f}\u{ff1a}\u{ff1f}\u{ff20}";

const MAX_URL_CHARS: usize = 65_536;
const SUB_DELIMS: &str = "!$&'()*+,;=";

fn value_error(message: &str) -> Fail {
    python_error("ValueError", message)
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

/// Python `urlsplit(url)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SplitUrl {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl SplitUrl {
    pub(crate) fn parse(url: &str) -> Result<Self, Fail> {
        let cleaned: String = url
            .trim_start_matches(|ch: char| ch <= ' ')
            .chars()
            .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
            .collect();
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
        Ok(Self {
            scheme,
            netloc: netloc.into(),
            path: path.into(),
            query: query.into(),
            fragment: fragment.into(),
        })
    }

    fn host_and_port(&self) -> (&str, &str) {
        let address = self.netloc.rsplit('@').next().unwrap_or(&self.netloc);
        match address.split_once('[') {
            Some((_, bracketed)) => {
                let (host, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (host, rest.split_once(':').map_or("", |(_, port)| port))
            }
            None => address.split_once(':').unwrap_or((address, "")),
        }
    }

    /// `parts.hostname or ""`.
    pub(crate) fn hostname(&self) -> String {
        let (host, _) = self.host_and_port();
        match host.split_once('%') {
            Some((name, zone)) => format!("{}%{zone}", name.to_lowercase()),
            None => host.to_lowercase(),
        }
    }

    /// `parts.hostname`, `None` when the URL has none.
    pub(crate) fn hostname_or_none(&self) -> Option<String> {
        Some(self.hostname()).filter(|host| !host.is_empty())
    }

    /// `parts.port`: `None` when the URL gives none.
    pub(crate) fn port(&self) -> Result<Option<u16>, Fail> {
        let (_, port) = self.host_and_port();
        if port.is_empty() {
            return Ok(None);
        }
        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(python_error(
                "ValueError",
                format!(
                    "Port could not be cast to integer value as {}",
                    python_repr_str(port)
                ),
            ));
        }
        let digits = port.trim_start_matches('0');
        if digits.is_empty() {
            return Ok(Some(0));
        }
        digits
            .parse()
            .map(Some)
            .map_err(|_| python_error("ValueError", "Port out of range 0-65535"))
    }

    /// Whether `username` or `password` is non-empty.
    pub(crate) fn has_credentials(&self) -> bool {
        self.netloc
            .rsplit_once('@')
            .is_some_and(|(userinfo, _)| !matches!(userinfo, "" | ":"))
    }

    /// Python `urlunsplit(parts)`.
    pub(crate) fn unsplit(&self) -> String {
        let path = &self.path;
        let mut url = if !self.netloc.is_empty() {
            let slash = if path.is_empty() || path.starts_with('/') {
                ""
            } else {
                "/"
            };
            format!("//{}{slash}{path}", self.netloc)
        } else if path.starts_with("//") || (!self.scheme.is_empty() && absolute_or_empty(path)) {
            format!("//{path}")
        } else {
            path.clone()
        };
        if !self.scheme.is_empty() {
            url = format!("{}:{url}", self.scheme);
        }
        if !self.query.is_empty() {
            url = format!("{url}?{}", self.query);
        }
        if !self.fragment.is_empty() {
            url = format!("{url}#{}", self.fragment);
        }
        url
    }
}

fn absolute_or_empty(path: &str) -> bool {
    path.is_empty() || path.starts_with('/')
}

fn is_scheme(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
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

/// Python `urljoin(base, url)` for an `http` or `https` base.
pub(crate) fn url_join(base: &str, url: &str) -> Result<String, Fail> {
    if url.is_empty() {
        return Ok(base.into());
    }
    let base = SplitUrl::parse(base)?;
    let mut target = SplitUrl::parse(url)?;
    if !target.scheme.is_empty() && target.scheme != base.scheme {
        return Ok(url.into());
    }
    target.scheme = base.scheme.clone();
    if !target.netloc.is_empty() {
        target.path = without_empty_params(&target.path).into();
        return Ok(target.unsplit());
    }
    target.netloc = base.netloc.clone();
    let (path, params) = split_params(&target.path);
    let (base_path, base_params) = split_params(&base.path);
    let (path, params) = if path.is_empty() && params.is_empty() {
        if target.query.is_empty() {
            target.query = base.query.clone();
        }
        (base_path.to_owned(), base_params)
    } else {
        (resolve_path(base_path, path), params)
    };
    target.path = if params.is_empty() {
        path
    } else {
        format!("{path};{params}")
    };
    Ok(target.unsplit())
}

/// `urlparse` cuts `;params` off the last path segment.
fn split_params(path: &str) -> (&str, &str) {
    let last_segment = path.rfind('/').unwrap_or(0);
    match path[last_segment..].find(';') {
        Some(at) => (&path[..last_segment + at], &path[last_segment + at + 1..]),
        None => (path, ""),
    }
}

fn without_empty_params(path: &str) -> &str {
    match split_params(path) {
        (without_params, "") => without_params,
        _ => path,
    }
}

fn resolve_path(base: &str, path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    if path.starts_with('/') {
        segments.extend(path.split('/'));
    } else {
        let mut parts: Vec<_> = base.split('/').collect();
        if parts.last().is_some_and(|last| !last.is_empty()) {
            parts.pop();
        }
        parts.extend(path.split('/'));
        let last = parts.len() - 1;
        segments.extend(
            parts
                .into_iter()
                .enumerate()
                .filter(|(at, part)| *at == 0 || *at == last || !part.is_empty())
                .map(|(_, part)| part),
        );
    }
    let mut resolved = Vec::new();
    for segment in &segments {
        match *segment {
            ".." => {
                resolved.pop();
            }
            "." => {}
            other => resolved.push(other),
        }
    }
    if matches!(segments.last(), Some(&"." | &"..")) {
        resolved.push("");
    }
    let joined = resolved.join("/");
    if joined.is_empty() {
        "/".into()
    } else {
        joined
    }
}

/// `str(httpx.URL(url))`, or the message of httpx's `InvalidURL`.
pub(crate) fn httpx_url(url: &str) -> Result<String, String> {
    httpx_url_with_query(url, None)
}

fn check_characters(url: &str) -> Result<(), String> {
    if url.chars().count() > MAX_URL_CHARS {
        return Err("URL too long".into());
    }
    let mut chars = url.chars().enumerate();
    match chars.find(|(_, ch)| ch.is_ascii_control()) {
        Some((at, bad)) => Err(format!(
            "Invalid non-printable ASCII character in URL, {} at position {at}.",
            python_repr_str(&bad.to_string())
        )),
        None => Ok(()),
    }
}

/// As `httpx_url`; `params`, when given, replace the query of `url`.
pub(crate) fn httpx_url_with_query(url: &str, params: Option<&str>) -> Result<String, String> {
    check_characters(url)?;
    let (scheme, rest) = match url.split_once(':') {
        Some((scheme, rest)) if scheme.is_empty() || is_scheme(scheme) => (scheme, rest),
        _ => ("", url),
    };
    let (rest, fragment) = split_marked(rest, '#');
    let (rest, query) = split_marked(rest, '?');
    let (authority, path) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
        None => ("", rest),
    };
    let authority = httpx_authority(authority, scheme)?;
    let path = if scheme.is_empty() && authority.is_empty() {
        for start in ["//", ":"] {
            if path.starts_with(start) {
                return Err(format!(
                    "Relative URLs cannot have a path starting with '{start}'"
                ));
            }
        }
        path.to_owned()
    } else {
        httpx_path(path)
    };
    let mut text = String::new();
    if !scheme.is_empty() {
        text.push_str(&format!("{}:", scheme.to_lowercase()));
    }
    if !authority.is_empty() {
        text.push_str(&format!("//{authority}"));
    }
    text.push_str(&quote(&path, "!$%&'()*+,/:;=@[\\]^|"));
    if let Some(query) = params.or(query) {
        text.push_str(&format!("?{}", quote(query, "!$%&'()*+,/:;=@[\\]^|?`{}")));
    }
    if let Some(fragment) = fragment {
        text.push_str(&format!(
            "#{}",
            quote(fragment, "!$%&'()*+,/:;=@[\\]^|?{}#")
        ));
    }
    Ok(text)
}

/// The error httpx raises for the `Location` of any redirect it receives, even
/// one that it is told not to follow: its class name and its text.
pub(crate) fn redirect_error(location: &str) -> Option<(&'static str, String)> {
    let url = match httpx_url(location) {
        Ok(url) => url,
        Err(error) => {
            let message = format!("Invalid URL in location header: {error}.");
            return Some(("RemoteProtocolError", message));
        }
    };
    let (scheme, rest) = url.split_once(':')?;
    let has_path = !rest.is_empty() && !rest.starts_with(['/', '?', '#']);
    (is_scheme(scheme) && has_path).then(|| {
        let message = "For absolute URLs, path must be empty or begin with '/'";
        ("InvalidURL", message.into())
    })
}

fn split_marked(text: &str, mark: char) -> (&str, Option<&str>) {
    match text.split_once(mark) {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    }
}

fn httpx_authority(authority: &str, scheme: &str) -> Result<String, String> {
    let (userinfo, address) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (host, rest) = match address.rfind(']') {
        Some(end) if address.starts_with('[') => address.split_at(end + 1),
        _ => address.split_at(address.find(':').unwrap_or(address.len())),
    };
    let port = rest.strip_prefix(':').unwrap_or(rest);
    let mut text = String::new();
    if !userinfo.is_empty() {
        text.push_str(&quote(userinfo, "!$%&'()*+,:"));
        text.push('@');
    }
    text.push_str(&httpx_host(host)?);
    if port.is_empty() {
        return Ok(text);
    }
    let number: i64 = port
        .trim()
        .parse()
        .map_err(|_| format!("Invalid port: {}", python_repr_str(port)))?;
    let default = match scheme {
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        "ftp" => 21,
        _ => -1,
    };
    if number != default {
        text.push_str(&format!(":{number}"));
    }
    Ok(text)
}

fn httpx_host(host: &str) -> Result<String, String> {
    let parts: Vec<_> = host.split('.').collect();
    let dotted_numbers = parts.len() == 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    if dotted_numbers {
        return match host.parse::<Ipv4Addr>() {
            Ok(_) => Ok(host.into()),
            Err(_) => Err(format!("Invalid IPv4 address: {}", python_repr_str(host))),
        };
    }
    if let Some(address) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        let bare = address.split_once('%').map_or(address, |(bare, _)| bare);
        return match bare.parse::<Ipv6Addr>() {
            Ok(_) => Ok(host.into()),
            Err(_) => Err(format!("Invalid IPv6 address: {}", python_repr_str(host))),
        };
    }
    if host.is_ascii() {
        return Ok(quote(
            &host.to_lowercase(),
            &format!("{SUB_DELIMS}\"`{{}}%|\\"),
        ));
    }
    url::Host::parse(&host.to_lowercase())
        .map(|name| name.to_string())
        .map_err(|_| format!("Invalid IDNA hostname: {}", python_repr_str(host)))
}

fn httpx_path(path: &str) -> String {
    let parts: Vec<_> = path.split('/').collect();
    if !parts.contains(&".") && !parts.contains(&"..") {
        return path.into();
    }
    let mut output: Vec<&str> = Vec::new();
    for part in parts {
        match part {
            "." => {}
            ".." => {
                if !output.is_empty() && output != [""] {
                    output.pop();
                }
            }
            other => output.push(other),
        }
    }
    output.join("/")
}

/// httpx `quote`: keeps `%xx` escapes and encodes what `safe` does not list.
pub(crate) fn quote(text: &str, safe: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    for (at, ch) in text.char_indices() {
        let hex = |offset: usize| bytes.get(at + offset).is_some_and(u8::is_ascii_hexdigit);
        let escape = ch == '%' && hex(1) && hex(2);
        let plain = ch.is_ascii_alphanumeric() || "-._~".contains(ch) || safe.contains(ch);
        if escape || plain {
            out.push(ch);
        } else {
            let mut buffer = [0; 4];
            for byte in ch.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Python `urlencode`, as httpx uses for `params`.
pub(crate) fn encode_query(pairs: &[(&str, &str)]) -> String {
    let encode = |text: &str| {
        text.split(' ')
            .map(|word| {
                word.bytes()
                    .map(|byte| match byte {
                        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                            char::from(byte).to_string()
                        }
                        _ => format!("%{byte:02X}"),
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("+")
    };
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../fixtures/parity-units/recon_text.json");

    #[test]
    fn hostnames_match_recorded_python_calls() {
        each_unit(UNITS, "hostname", |args, expected| {
            let url = args[0].as_str().unwrap();
            match SplitUrl::parse(url) {
                Ok(parsed) => assert_eq!(parsed.hostname(), *expected, "{url}"),
                Err(_) => assert_eq!(expected["raises"], "ValueError", "{url}"),
            }
        });
    }

    #[test]
    fn joined_urls_match_recorded_python_calls() {
        each_unit(UNITS, "url_join", |args, expected| {
            let (base, url) = (args[0].as_str().unwrap(), args[1].as_str().unwrap());
            match url_join(base, url) {
                Ok(joined) => assert_eq!(joined, *expected, "{base} {url}"),
                Err(_) => assert_eq!(expected["raises"], "ValueError", "{base} {url}"),
            }
        });
    }

    #[test]
    fn httpx_urls_match_recorded_python_calls() {
        each_unit(UNITS, "httpx_url", |args, expected| {
            let url = args[0].as_str().unwrap();
            match httpx_url(url) {
                Ok(text) => assert_eq!(text, *expected, "{url}"),
                Err(message) => {
                    assert_eq!(expected["raises"], "InvalidURL", "{url}");
                    assert_eq!(message, expected["message"].as_str().unwrap(), "{url}");
                }
            }
        });
    }
}
