//! The small `urllib.parse.urlsplit` subset shared by sandbox URL policies.

use std::borrow::Cow;
use std::fmt;
use std::net::Ipv6Addr;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UrlPartsError {
    InvalidPort(String),
    InvalidIpv6Url,
    InvalidBracketHost(String),
    InvalidIpvFuture,
    InvalidNfkcNetloc(String),
}

impl fmt::Display for UrlPartsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPort(message) => f.write_str(message),
            Self::InvalidIpv6Url => f.write_str("Invalid IPv6 URL"),
            Self::InvalidBracketHost(host) => {
                write!(f, "'{host}' does not appear to be an IPv4 or IPv6 address")
            }
            Self::InvalidIpvFuture => f.write_str("IPvFuture address is invalid"),
            Self::InvalidNfkcNetloc(netloc) => write!(
                f,
                "netloc '{netloc}' contains invalid characters under NFKC normalization"
            ),
        }
    }
}

/// Python strips leading C0 controls/spaces and removes TAB, CR and LF before
/// splitting. Callers that need byte identity, such as the `original` transform,
/// return before invoking this helper.
pub(crate) fn normalized_urlsplit_input(url: &str) -> Cow<'_, str> {
    let trimmed = url.trim_start_matches(|ch: char| ch <= ' ');
    if trimmed
        .bytes()
        .any(|byte| matches!(byte, b'\t' | b'\r' | b'\n'))
    {
        Cow::Owned(
            trimmed
                .chars()
                .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
                .collect::<String>(),
        )
    } else {
        Cow::Borrowed(trimmed)
    }
}

pub(crate) fn split_scheme(url: &str) -> (Option<&str>, &str) {
    match url.split_once(':') {
        Some((candidate, rest)) if valid_scheme(candidate) => (Some(candidate), rest),
        _ => (None, url),
    }
}

pub(crate) struct UrlParts<'a> {
    scheme: Option<&'a str>,
    authority: &'a str,
    suffix: &'a str,
}

impl<'a> UrlParts<'a> {
    pub(crate) fn split(url: &'a str) -> Option<Self> {
        let (scheme, after_scheme) = split_scheme(url);
        let after_slashes = after_scheme.strip_prefix("//")?;
        let end = after_slashes
            .find(&['/', '?', '#'][..])
            .unwrap_or(after_slashes.len());
        Some(Self {
            scheme,
            authority: &after_slashes[..end],
            suffix: &after_slashes[end..],
        })
    }

    pub(crate) fn hostname(&self) -> String {
        let host_port = self.authority.rsplit('@').next().unwrap_or_default();
        let raw = if let Some(bracketed) = host_port.strip_prefix('[') {
            bracketed.split_once(']').map_or("", |(host, _)| host)
        } else {
            host_port.split(':').next().unwrap_or_default()
        };
        raw.to_lowercase()
    }

    pub(crate) fn authority(&self) -> &str {
        self.authority
    }

    pub(crate) fn path(&self) -> &str {
        self.suffix.split(&['?', '#'][..]).next().unwrap_or("")
    }

    pub(crate) fn validate(&self) -> Result<(), UrlPartsError> {
        self.validate_brackets()?;
        self.validate_netloc()
    }

    fn validate_brackets(&self) -> Result<(), UrlPartsError> {
        let host_port = self.authority.rsplit('@').next().unwrap_or_default();
        if !host_port.bytes().any(|byte| matches!(byte, b'[' | b']')) {
            return Ok(());
        }
        let Some(bracketed) = host_port.strip_prefix('[') else {
            return Err(UrlPartsError::InvalidIpv6Url);
        };
        let Some((host, rest)) = bracketed.split_once(']') else {
            return Err(UrlPartsError::InvalidIpv6Url);
        };
        if rest.bytes().any(|byte| matches!(byte, b'[' | b']'))
            || (!rest.is_empty() && !rest.starts_with(':'))
        {
            return Err(UrlPartsError::InvalidIpv6Url);
        }
        if let Some(future) = host.strip_prefix('v') {
            let valid = future.split_once('.').is_some_and(|(version, address)| {
                !version.is_empty()
                    && version.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && !address.is_empty()
            });
            return if valid {
                Ok(())
            } else {
                Err(UrlPartsError::InvalidIpvFuture)
            };
        }
        if host.parse::<Ipv6Addr>().is_err() {
            return Err(UrlPartsError::InvalidBracketHost(host.to_owned()));
        }
        Ok(())
    }

    fn validate_netloc(&self) -> Result<(), UrlPartsError> {
        if self.authority.is_ascii() {
            return Ok(());
        }
        let stripped: String = self
            .authority
            .chars()
            .filter(|ch| !matches!(*ch, '@' | ':' | '#' | '?'))
            .collect();
        let normalized: String = stripped.nfkc().collect();
        if normalized != stripped && normalized.contains(&['/', '?', '#', '@', ':'][..]) {
            return Err(UrlPartsError::InvalidNfkcNetloc(self.authority.to_owned()));
        }
        Ok(())
    }

    pub(crate) fn port(&self) -> Result<Option<u16>, UrlPartsError> {
        let host_port = self.authority.rsplit('@').next().unwrap_or_default();
        let raw = if let Some(bracketed) = host_port.strip_prefix('[') {
            bracketed
                .split_once(']')
                .and_then(|(_, rest)| rest.strip_prefix(':'))
        } else {
            host_port.split_once(':').map(|(_, rest)| rest)
        };
        let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
            return Ok(None);
        };
        if !raw.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(UrlPartsError::InvalidPort(format!(
                "Port could not be cast to integer value as '{raw}'"
            )));
        }
        raw.parse::<u16>()
            .map(Some)
            .map_err(|_| UrlPartsError::InvalidPort("Port out of range 0-65535".to_owned()))
    }

    pub(crate) fn replace_host(&self, host: &str) -> String {
        let mut output = String::new();
        if let Some(scheme) = self.scheme {
            output.push_str(&scheme.to_ascii_lowercase());
            output.push(':');
        }
        output.push_str("//");
        output.push_str(host);

        let (before_fragment, fragment) = self
            .suffix
            .split_once('#')
            .map_or((self.suffix, None), |(before, after)| (before, Some(after)));
        let (path, query) = before_fragment
            .split_once('?')
            .map_or((before_fragment, None), |(before, after)| {
                (before, Some(after))
            });
        output.push_str(path);
        if let Some(query) = query.filter(|query| !query.is_empty()) {
            output.push('?');
            output.push_str(query);
        }
        if let Some(fragment) = fragment.filter(|fragment| !fragment.is_empty()) {
            output.push('#');
            output.push_str(fragment);
        }
        output
    }
}

fn valid_scheme(candidate: &str) -> bool {
    let mut bytes = candidate.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}
