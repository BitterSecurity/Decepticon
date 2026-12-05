//! Domain-independent URL variants used by the sandbox fetch grid.

use std::collections::HashSet;
use std::fmt;

use crate::url_parts::{UrlParts, UrlPartsError, normalized_urlsplit_input};

pub const TRANSFORMS: [&str; 4] = ["original", "mobile_subdomain", "am_prefix", "drop_www"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformError {
    UnknownTransform(String),
    InvalidPort(String),
    InvalidIpv6Url,
    InvalidBracketHost(String),
    InvalidIpvFuture,
    InvalidNfkcNetloc(String),
}

impl fmt::Display for TransformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTransform(name) => write!(
                f,
                "Unknown transform: '{}'. Known: ['original', 'mobile_subdomain', 'am_prefix', 'drop_www']",
                name.replace('\\', "\\\\").replace('\'', "\\'")
            ),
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

impl std::error::Error for TransformError {}

impl From<UrlPartsError> for TransformError {
    fn from(value: UrlPartsError) -> Self {
        match value {
            UrlPartsError::InvalidPort(message) => Self::InvalidPort(message),
            UrlPartsError::InvalidIpv6Url => Self::InvalidIpv6Url,
            UrlPartsError::InvalidBracketHost(host) => Self::InvalidBracketHost(host),
            UrlPartsError::InvalidIpvFuture => Self::InvalidIpvFuture,
            UrlPartsError::InvalidNfkcNetloc(netloc) => Self::InvalidNfkcNetloc(netloc),
        }
    }
}

/// Apply a named transform. `None` means the rule does not apply to this URL.
pub fn apply_transform(name: &str, url: &str) -> Result<Option<String>, TransformError> {
    if name == "original" {
        return Ok(Some(url.to_owned()));
    }
    if !TRANSFORMS.contains(&name) {
        return Err(TransformError::UnknownTransform(name.to_owned()));
    }

    let normalized = normalized_urlsplit_input(url);
    let Some(parts) = UrlParts::split(&normalized) else {
        return Ok(None);
    };
    parts.validate().map_err(TransformError::from)?;
    let host = parts.hostname();
    let replacement = match name {
        "mobile_subdomain" if host.starts_with("www.") => {
            let mut new_host = format!("m.{}", &host[4..]);
            if let Some(port) = parts.port().map_err(TransformError::from)?
                && port != 0
            {
                new_host.push(':');
                new_host.push_str(&port.to_string());
            }
            Some(new_host)
        }
        "am_prefix"
            if !host.is_empty()
                && !host.starts_with("m.")
                && host.matches('.').count() < 2
                && !host.starts_with("www.") =>
        {
            Some(format!("m.{host}"))
        }
        "drop_www" if host.starts_with("www.") => Some(host[4..].to_owned()),
        _ => None,
    };
    Ok(replacement.map(|new_host| parts.replace_host(&new_host)))
}

/// Return the first occurrence of each resulting URL in the caller's transform order.
pub fn iter_transformed(
    url: &str,
    order: &[&str],
) -> Result<Vec<(String, String)>, TransformError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &name in order {
        if let Some(new_url) = apply_transform(name, url)?
            && seen.insert(new_url.clone())
        {
            out.push((name.to_owned(), new_url));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{TransformError, apply_transform, iter_transformed};

    #[test]
    fn original_is_byte_identical_and_unknown_name_is_an_error() {
        let url = "HTTPS://WWW.Example.com:8443/a%2Fb?q=%2F#frag";
        assert_eq!(
            apply_transform("original", url).unwrap(),
            Some(url.to_owned())
        );
        assert_eq!(
            apply_transform("warp_drive", url).unwrap_err().to_string(),
            "Unknown transform: 'warp_drive'. Known: ['original', 'mobile_subdomain', 'am_prefix', 'drop_www']"
        );
    }

    #[test]
    fn transform_cases_recorded_from_python() {
        let cases = [
            (
                "mobile_subdomain",
                "https://www.example.com/a?b=1",
                Some("https://m.example.com/a?b=1"),
            ),
            (
                "mobile_subdomain",
                "HTTPS://WWW.Example.com:8443/a%2Fb?q=%2F#frag",
                Some("https://m.example.com:8443/a%2Fb?q=%2F#frag"),
            ),
            (
                "drop_www",
                "HTTPS://WWW.Example.com:8443/a%2Fb?q=%2F#frag",
                Some("https://example.com/a%2Fb?q=%2F#frag"),
            ),
            (
                "am_prefix",
                "https://user:secret@example.com:443/a?x=1#f",
                Some("https://m.example.com/a?x=1#f"),
            ),
            (
                "mobile_subdomain",
                "//www.example.com:8080/a?x=1#f",
                Some("//m.example.com:8080/a?x=1#f"),
            ),
            ("am_prefix", "http://[::1]:8080/a", Some("http://m.::1/a")),
            (
                "drop_www",
                "https://www.example.com:bad/a",
                Some("https://example.com/a"),
            ),
            (
                "am_prefix",
                "https://EXAMPLE.COM/a?#",
                Some("https://m.example.com/a"),
            ),
            ("am_prefix", "www.example.com/a", None),
            ("mobile_subdomain", "https://example.com/a", None),
            ("am_prefix", "https://www.example.com/a", None),
            ("am_prefix", "https://a.b.example.com/a", None),
            ("am_prefix", "https://m.example.com/a", None),
            ("drop_www", "https://example.com/a", None),
        ];
        for (name, url, expected) in cases {
            assert_eq!(
                apply_transform(name, url).unwrap().as_deref(),
                expected,
                "{name}: {url}"
            );
        }
    }

    #[test]
    fn mobile_rejects_an_invalid_port_only_when_the_rule_applies() {
        assert_eq!(
            apply_transform("mobile_subdomain", "https://www.example.com:bad/a"),
            Err(TransformError::InvalidPort(
                "Port could not be cast to integer value as 'bad'".to_owned()
            ))
        );
        assert_eq!(
            apply_transform("mobile_subdomain", "https://example.com:bad/a"),
            Ok(None)
        );
    }

    #[test]
    fn iteration_preserves_order_and_skips_duplicate_urls() {
        assert_eq!(
            iter_transformed(
                "https://example.com/x",
                &[
                    "original",
                    "drop_www",
                    "mobile_subdomain",
                    "am_prefix",
                    "original"
                ]
            )
            .unwrap(),
            vec![
                ("original".to_owned(), "https://example.com/x".to_owned()),
                ("am_prefix".to_owned(), "https://m.example.com/x".to_owned())
            ]
        );
        assert_eq!(
            iter_transformed(
                "https://www.example.com/x",
                &["original", "mobile_subdomain", "drop_www"]
            )
            .unwrap(),
            vec![
                (
                    "original".to_owned(),
                    "https://www.example.com/x".to_owned()
                ),
                (
                    "mobile_subdomain".to_owned(),
                    "https://m.example.com/x".to_owned()
                ),
                ("drop_www".to_owned(), "https://example.com/x".to_owned())
            ]
        );
    }

    #[test]
    fn urlsplit_control_cleanup_and_ipv6_errors_match_python() {
        let raw = "\u{0} \tHTTPS://WWW.Example.com:8443/a\r\n?x=\t1#f";
        assert_eq!(
            apply_transform("original", raw).unwrap(),
            Some(raw.to_owned())
        );
        assert_eq!(
            apply_transform("mobile_subdomain", raw).unwrap(),
            Some("https://m.example.com:8443/a?x=1#f".to_owned())
        );
        assert_eq!(
            apply_transform("drop_www", raw).unwrap(),
            Some("https://example.com/a?x=1#f".to_owned())
        );
        assert_eq!(
            apply_transform("am_prefix", "\u{1f} https://example.com/a\tb\r?x=\ny#f").unwrap(),
            Some("https://m.example.com/ab?x=y#f".to_owned())
        );

        let malformed = "https://[::1/a";
        assert_eq!(
            apply_transform("original", malformed).unwrap(),
            Some(malformed.to_owned())
        );
        for name in ["mobile_subdomain", "am_prefix", "drop_www"] {
            assert_eq!(
                apply_transform(name, malformed),
                Err(TransformError::InvalidIpv6Url)
            );
        }
        assert_eq!(
            apply_transform("am_prefix", "https://[bad]/a"),
            Err(TransformError::InvalidBracketHost("bad".to_owned()))
        );
        assert_eq!(
            apply_transform("am_prefix", "https://[v1.abc]/a").unwrap(),
            Some("https://m.v1.abc/a".to_owned())
        );
    }

    #[test]
    fn nfkc_netloc_delimiters_raise_before_transform_selection() {
        for (url, netloc) in [
            ("https://example.com／evil.test/x", "example.com／evil.test"),
            ("https://user＠example.com/x", "user＠example.com"),
            ("https://example.com：443/x", "example.com：443"),
            ("https://example.com℀evil.test/x", "example.com℀evil.test"),
        ] {
            assert_eq!(
                apply_transform("original", url).unwrap(),
                Some(url.to_owned())
            );
            for name in ["mobile_subdomain", "am_prefix", "drop_www"] {
                assert_eq!(
                    apply_transform(name, url),
                    Err(TransformError::InvalidNfkcNetloc(netloc.to_owned())),
                    "{name}: {url}"
                );
            }
        }
        assert_eq!(
            apply_transform("am_prefix", "https://ｅxample.com/x").unwrap(),
            Some("https://m.ｅxample.com/x".to_owned())
        );
    }
}
