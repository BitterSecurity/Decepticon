//! URL handling with the results of Python's `urllib.parse` and httpx.

use std::net::{Ipv4Addr, Ipv6Addr};

use quantum_agent_harness::prelude::Fail;

use crate::evidence::python_repr_str;
use crate::python_tool::python_error;

/// Characters whose NFKC form contains one of `/?#@:`; Python refuses them in a host.
const HOST_LOOKALIKES: &str = "\u{2047}\u{2048}\u{2049}\u{2100}\u{2101}\u{2105}\u{2106}\u{2a74}\u{fe13}\u{fe16}\u{fe55}\u{fe56}\u{fe5f}\u{fe6b}\u{ff03}\u{ff0f}\u{ff1a}\u{ff1f}\u{ff20}";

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

fn is_scheme(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
}

fn absolute_or_empty(path: &str) -> bool {
    path.is_empty() || path.starts_with('/')
}
