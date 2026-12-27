//! SSRF and redirect policy for the sandbox-side web engine.
//!
//! Managed engagement sessions rely on their admitted OpenShell policy for
//! network scope. Public-web sessions have a different destination policy;
//! the Rust HTTP adapter validates DNS answers and gives only a checked
//! address to the connection resolver.

use std::collections::HashSet;
use std::env;
use std::net::{IpAddr, ToSocketAddrs};

use crate::url_parts::{UrlParts, normalized_urlsplit_input, split_scheme};

pub const DEFAULT_MAX_REDIRECTS: usize = 10;

pub trait DnsResolver {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<String>, String>;
}

pub struct SystemResolver;

impl DnsResolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<String>, String> {
        let addresses = (host, port)
            .to_socket_addrs()
            .map_err(|err| err.to_string())?;
        let mut seen = HashSet::new();
        Ok(addresses
            .map(|address| address.ip().to_string())
            .filter(|address| seen.insert(address.clone()))
            .collect())
    }
}

/// The caller constructs this once from the sandbox's admitted session state.
/// Engagement `allow_private` skips address checks but never the HTTP scheme check.
pub struct SafetyPolicy<R> {
    resolver: R,
    mode: SafetyMode,
}

#[derive(Clone, Copy)]
enum SafetyMode {
    Engagement {
        allow_private: bool,
        resolve_fail_open: bool,
    },
    PublicWeb,
}

impl<R: DnsResolver> SafetyPolicy<R> {
    pub fn new(resolver: R, allow_private: bool, resolve_fail_open: bool) -> Self {
        Self {
            resolver,
            mode: SafetyMode::Engagement {
                allow_private,
                resolve_fail_open,
            },
        }
    }

    pub fn public_web(resolver: R) -> Self {
        Self {
            resolver,
            mode: SafetyMode::PublicWeb,
        }
    }

    pub(crate) fn is_public_web(&self) -> bool {
        matches!(self.mode, SafetyMode::PublicWeb)
    }

    pub(crate) fn allows_private(&self) -> bool {
        matches!(
            self.mode,
            SafetyMode::Engagement {
                allow_private: true,
                ..
            }
        )
    }

    /// Classify URL form before transport; public hostname DNS is checked at connect time.
    pub fn classify_url(&self, url: &str) -> (bool, String) {
        let normalized = normalized_urlsplit_input(url);
        let (scheme, _) = split_scheme(&normalized);
        let scheme = scheme.unwrap_or_default().to_ascii_lowercase();
        let parts = UrlParts::split(&normalized);
        if let Some(parts) = &parts
            && let Err(err) = parts.validate()
        {
            return (false, format!("parse_error:{err}"));
        }
        if scheme != "http" && scheme != "https" {
            return (
                false,
                format!(
                    "scheme:{}",
                    if scheme.is_empty() { "none" } else { &scheme }
                ),
            );
        }
        let Some(parts) = parts else {
            return (false, "no_host".to_owned());
        };
        let host = parts.hostname();
        if host.is_empty() {
            return (false, "no_host".to_owned());
        }
        if matches!(self.mode, SafetyMode::PublicWeb) {
            let normalized_host = host.trim_end_matches('.').to_ascii_lowercase();
            if normalized_host == "localhost" || normalized_host.ends_with(".localhost") {
                return (false, format!("host_blocked:{host}"));
            }
            let parsed = match url::Url::parse(&normalized) {
                Ok(parsed) => parsed,
                Err(_) => return (false, "resolve_failed_blocked".to_owned()),
            };
            match parsed.host() {
                Some(url::Host::Ipv4(ip)) => {
                    if normalized_host != ip.to_string() || host != normalized_host {
                        return (false, format!("noncanonical_ip:{host}"));
                    }
                    return if ip_blocked(ip.into()) {
                        (false, format!("ip_blocked:{host}"))
                    } else {
                        (true, "public_ip".to_owned())
                    };
                }
                Some(url::Host::Ipv6(ip)) => {
                    return if ip_blocked(ip.into()) {
                        (false, format!("ip_blocked:{host}"))
                    } else {
                        (false, "ipv6_not_supported".to_owned())
                    };
                }
                Some(url::Host::Domain(_)) => {
                    return (true, "public".to_owned());
                }
                None => return (false, "no_host".to_owned()),
            }
        }
        if matches!(
            self.mode,
            SafetyMode::Engagement {
                allow_private: true,
                ..
            }
        ) {
            return (true, "allow_private".to_owned());
        }

        if let Ok(ip) = host.parse::<IpAddr>() {
            return if ip_blocked(ip) {
                (false, format!("ip_blocked:{host}"))
            } else {
                (true, "public_ip".to_owned())
            };
        }

        let port = match parts.port() {
            Ok(Some(port)) if port != 0 => port,
            Ok(_) if scheme == "https" => 443,
            Ok(_) => 80,
            Err(_) => return self.resolution_failure(),
        };
        let ips = match self.resolver.resolve(&host, port) {
            Ok(ips) => ips,
            Err(_) => return self.resolution_failure(),
        };
        for ip in ips {
            if ip_blocked_str(&ip) {
                return (false, format!("resolves_internal:{host}->{ip}"));
            }
        }
        (true, "public".to_owned())
    }

    fn resolution_failure(&self) -> (bool, String) {
        if matches!(
            self.mode,
            SafetyMode::Engagement {
                resolve_fail_open: true,
                ..
            }
        ) {
            (true, "resolve_failed_allow".to_owned())
        } else {
            (false, "resolve_failed_blocked".to_owned())
        }
    }
}

impl SafetyPolicy<SystemResolver> {
    /// Read the same opt-in environment as the Python sandbox command.
    pub fn from_environment() -> Self {
        if public_web_session() {
            Self::public_web(SystemResolver)
        } else {
            Self::new(SystemResolver, allow_private_default(), resolve_fail_open())
        }
    }
}

pub fn kernel_enforced() -> bool {
    env::var("DECEPTICON_MANAGED_SESSION").is_ok_and(|value| value == "1")
}

pub fn public_web_session() -> bool {
    env::var("DECEPTICON_OPEN_WEB_SESSION").is_ok_and(|value| value == "1")
}

pub fn allow_private_default() -> bool {
    !public_web_session() && (kernel_enforced() || env_true("INSANE_ALLOW_PRIVATE"))
}

pub fn resolve_fail_open() -> bool {
    !public_web_session() && env_true("INSANE_RESOLVE_FAIL_OPEN")
}

fn env_true(name: &str) -> bool {
    env::var(name).is_ok_and(|value| opt_in_value(&value))
}

fn opt_in_value(value: &str) -> bool {
    matches!(value, "1" | "true" | "yes")
}

/// Python requests HTTP/1.1 for cleartext curl requests to avoid h2c upgrade.
pub fn force_http_1_1(url: &str) -> bool {
    url.get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
}

/// Case-insensitive Location lookup; the last matching header wins like the
/// Python dictionary comprehension used by the original engine.
pub fn location_of(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))
        .map(|(_, value)| value.as_str())
}

pub fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolve the target before applying both SSRF and RoE checks to that hop.
/// Transport callers must disable automatic redirects and validate every URL.
pub fn resolve_redirect(base_url: &str, location: &str) -> Result<String, url::ParseError> {
    url::Url::parse(base_url)
        .and_then(|base| base.join(location))
        .map(|url| url.to_string())
}

/// Preserve the Python classifier's invalid-IP behavior: an unparseable DNS
/// answer does not itself make the URL internal.
pub fn ip_blocked_str(value: &str) -> bool {
    value.parse::<IpAddr>().is_ok_and(ip_blocked)
}

pub fn ip_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => blocked_v4(u32::from(ip)),
        IpAddr::V6(ip) => {
            let value = u128::from(ip);
            // Python unwraps both forms before applying its address categories.
            if in_v6(value, 0x00000000000000000000ffff00000000, 96)
                || in_v6(value, 0x0064ff9b000000000000000000000000, 96)
            {
                return blocked_v4(value as u32);
            }
            let private = V6_PRIVATE
                .iter()
                .any(|&(base, bits)| in_v6(value, base, bits))
                && !V6_PRIVATE_EXCEPTIONS
                    .iter()
                    .any(|&(base, bits)| in_v6(value, base, bits));
            private
                || V6_RESERVED
                    .iter()
                    .any(|&(base, bits)| in_v6(value, base, bits))
                || in_v6(value, 0xff000000000000000000000000000000, 8)
        }
    }
}

fn blocked_v4(value: u32) -> bool {
    let private = V4_PRIVATE
        .iter()
        .any(|&(base, bits)| in_v4(value, base, bits))
        && !V4_PRIVATE_EXCEPTIONS
            .iter()
            .any(|&(base, bits)| in_v4(value, base, bits));
    private || in_v4(value, 0xe0000000, 4) // multicast 224.0.0.0/4
}

fn in_v4(value: u32, base: u32, bits: u8) -> bool {
    value >> (32 - bits) == base >> (32 - bits)
}

fn in_v6(value: u128, base: u128, bits: u8) -> bool {
    value >> (128 - bits) == base >> (128 - bits)
}

// Source: Python 3.13.7 ipaddress address-category networks. Keep the NAT64
// and mapped-v4 unwrap above the IPv6 reserved check. Refresh this table from
// the source interpreter when changing the Python baseline.
const V4_PRIVATE: &[(u32, u8)] = &[
    (0x00000000, 8),  // 0.0.0.0/8
    (0x0a000000, 8),  // 10.0.0.0/8
    (0x7f000000, 8),  // 127.0.0.0/8
    (0xa9fe0000, 16), // 169.254.0.0/16
    (0xac100000, 12), // 172.16.0.0/12
    (0xc0000000, 24), // 192.0.0.0/24
    (0xc00000aa, 31), // 192.0.0.170/31
    (0xc0000200, 24), // 192.0.2.0/24
    (0xc0a80000, 16), // 192.168.0.0/16
    (0xc6120000, 15), // 198.18.0.0/15
    (0xc6336400, 24), // 198.51.100.0/24
    (0xcb007100, 24), // 203.0.113.0/24
    (0xf0000000, 4),  // 240.0.0.0/4
    (0xffffffff, 32), // 255.255.255.255/32
];
const V4_PRIVATE_EXCEPTIONS: &[(u32, u8)] = &[
    (0xc0000009, 32), // 192.0.0.9/32
    (0xc000000a, 32), // 192.0.0.10/32
];
const V6_PRIVATE: &[(u128, u8)] = &[
    (0x00000000000000000000000000000001, 128), // ::1/128
    (0x00000000000000000000000000000000, 128), // ::/128
    (0x00000000000000000000ffff00000000, 96),  // ::ffff:0.0.0.0/96
    (0x0064ff9b000100000000000000000000, 48),  // 64:ff9b:1::/48
    (0x01000000000000000000000000000000, 64),  // 100::/64
    (0x20010000000000000000000000000000, 23),  // 2001::/23
    (0x20010db8000000000000000000000000, 32),  // 2001:db8::/32
    (0x20020000000000000000000000000000, 16),  // 2002::/16
    (0x3fff0000000000000000000000000000, 20),  // 3fff::/20
    (0xfc000000000000000000000000000000, 7),   // fc00::/7
    (0xfe800000000000000000000000000000, 10),  // fe80::/10
];
const V6_PRIVATE_EXCEPTIONS: &[(u128, u8)] = &[
    (0x20010001000000000000000000000001, 128), // 2001:1::1/128
    (0x20010001000000000000000000000002, 128), // 2001:1::2/128
    (0x20010003000000000000000000000000, 32),  // 2001:3::/32
    (0x20010004011200000000000000000000, 48),  // 2001:4:112::/48
    (0x20010020000000000000000000000000, 28),  // 2001:20::/28
    (0x20010030000000000000000000000000, 28),  // 2001:30::/28
];
const V6_RESERVED: &[(u128, u8)] = &[
    (0x00000000000000000000000000000000, 8), // ::/8
    (0x01000000000000000000000000000000, 8), // 100::/8
    (0x02000000000000000000000000000000, 7), // 200::/7
    (0x04000000000000000000000000000000, 6), // 400::/6
    (0x08000000000000000000000000000000, 5), // 800::/5
    (0x10000000000000000000000000000000, 4), // 1000::/4
    (0x40000000000000000000000000000000, 3), // 4000::/3
    (0x60000000000000000000000000000000, 3), // 6000::/3
    (0x80000000000000000000000000000000, 3), // 8000::/3
    (0xa0000000000000000000000000000000, 3), // a000::/3
    (0xc0000000000000000000000000000000, 3), // c000::/3
    (0xe0000000000000000000000000000000, 4), // e000::/4
    (0xf0000000000000000000000000000000, 5), // f000::/5
    (0xf8000000000000000000000000000000, 6), // f800::/6
    (0xfe000000000000000000000000000000, 9), // fe00::/9
];

#[cfg(test)]
mod tests {
    use super::{
        DnsResolver, SafetyPolicy, force_http_1_1, ip_blocked_str, is_redirect, location_of,
        opt_in_value, resolve_redirect,
    };

    struct StubResolver {
        host: &'static str,
        port: u16,
        answers: Result<Vec<String>, ()>,
    }

    impl DnsResolver for StubResolver {
        fn resolve(&self, host: &str, port: u16) -> Result<Vec<String>, String> {
            assert_eq!(host, self.host);
            assert_eq!(port, self.port);
            self.answers
                .clone()
                .map_err(|()| "resolver failed".to_owned())
        }
    }

    fn resolver(answers: &[&str]) -> StubResolver {
        StubResolver {
            host: "target.example",
            port: 80,
            answers: Ok(answers.iter().map(|answer| (*answer).to_owned()).collect()),
        }
    }

    #[test]
    fn python_313_ip_categories_and_exceptions() {
        let cases = [
            ("127.0.0.1", true),
            ("10.0.0.5", true),
            ("192.168.1.1", true),
            ("169.254.169.254", true),
            ("198.18.0.2", true),
            ("192.0.0.8", true),
            ("192.0.0.9", false),
            ("192.0.0.10", false),
            ("192.0.0.11", true),
            ("100.64.0.1", false),
            ("224.0.0.1", true),
            ("240.0.0.1", true),
            ("0.0.0.0", true),
            ("8.8.8.8", false),
            ("20.200.245.245", false),
            ("::1", true),
            ("2001:1::1", false),
            ("2001:3::1", false),
            ("2001:4:112::1", false),
            ("2001:20::1", false),
            ("2001:30::1", false),
            ("2001:db8::1", true),
            ("3fff::1", true),
            ("fec0::1", false),
            ("ff00::1", true),
            ("64:ff9b:1::1", true),
            ("64:ff9b::14c8:f5f5", false),
            ("64:ff9b::c0a8:101", true),
            ("::ffff:8.8.8.8", false),
            ("::ffff:127.0.0.1", true),
            ("2606:4700::6810:b22", false),
            ("not-an-ip", false),
        ];
        for (ip, blocked) in cases {
            assert_eq!(ip_blocked_str(ip), blocked, "{ip}");
        }
    }

    #[test]
    fn literal_ip_and_scheme_checks_precede_dns() {
        let policy = SafetyPolicy::new(resolver(&[]), false, false);
        assert_eq!(
            policy.classify_url("ftp://target.example/x"),
            (false, "scheme:ftp".to_owned())
        );
        assert_eq!(
            policy.classify_url("https:///missing"),
            (false, "no_host".to_owned())
        );
        assert_eq!(
            policy.classify_url("https://8.8.8.8/x"),
            (true, "public_ip".to_owned())
        );
        assert_eq!(
            policy.classify_url("https://127.0.0.1/x"),
            (false, "ip_blocked:127.0.0.1".to_owned())
        );
        assert_eq!(
            policy.classify_url("https://169.254.169.254/latest/meta-data/"),
            (false, "ip_blocked:169.254.169.254".to_owned())
        );
        assert_eq!(
            policy.classify_url("https://[64:ff9b::14c8:f5f5]/x"),
            (true, "public_ip".to_owned())
        );
        assert_eq!(
            policy.classify_url("https://[64:ff9b::c0a8:101]/x"),
            (false, "ip_blocked:64:ff9b::c0a8:101".to_owned())
        );
    }

    #[test]
    fn malformed_brackets_fail_before_managed_bypass() {
        for allow_private in [false, true] {
            let policy = SafetyPolicy::new(resolver(&[]), allow_private, false);
            assert_eq!(
                policy.classify_url("https://[::1/a"),
                (false, "parse_error:Invalid IPv6 URL".to_owned())
            );
        }
    }

    #[test]
    fn nfkc_netloc_delimiters_fail_before_managed_bypass() {
        let policy = SafetyPolicy::new(resolver(&[]), true, false);
        for (url, netloc) in [
            ("https://example.com／evil.test/x", "example.com／evil.test"),
            ("https://user＠example.com/x", "user＠example.com"),
            ("https://example.com：443/x", "example.com：443"),
            ("https://example.com℀evil.test/x", "example.com℀evil.test"),
        ] {
            assert_eq!(
                policy.classify_url(url),
                (
                    false,
                    format!(
                        "parse_error:netloc '{netloc}' contains invalid characters under NFKC normalization"
                    )
                ),
                "{url}"
            );
        }
        assert_eq!(
            policy.classify_url("https://ｅxample.com/x"),
            (true, "allow_private".to_owned())
        );
    }

    #[test]
    fn managed_policy_defers_address_check_but_keeps_schemes() {
        let policy = SafetyPolicy::new(resolver(&["198.18.0.2"]), true, false);
        assert_eq!(
            policy.classify_url("http://target.example/"),
            (true, "allow_private".to_owned())
        );
        assert_eq!(
            policy.classify_url("file:///etc/passwd"),
            (false, "scheme:file".to_owned())
        );
        assert_eq!(
            policy.classify_url("http://target.example:bad/x"),
            (true, "allow_private".to_owned())
        );
        assert!(opt_in_value("true"));
        assert!(opt_in_value("yes"));
        assert!(!opt_in_value("TRUE"));
    }

    #[test]
    fn dns_answers_are_all_checked_and_resolver_errors_fail_closed() {
        let public = SafetyPolicy::new(resolver(&["8.8.8.8", "20.200.245.245"]), false, false);
        assert_eq!(
            public.classify_url("http://target.example/"),
            (true, "public".to_owned())
        );
        let mixed = SafetyPolicy::new(resolver(&["8.8.8.8", "127.0.0.1"]), false, false);
        assert_eq!(
            mixed.classify_url("http://target.example/"),
            (
                false,
                "resolves_internal:target.example->127.0.0.1".to_owned()
            )
        );
        let synthetic = SafetyPolicy::new(resolver(&["198.18.0.2"]), false, false);
        assert_eq!(
            synthetic.classify_url("http://target.example/"),
            (
                false,
                "resolves_internal:target.example->198.18.0.2".to_owned()
            )
        );

        let failing = StubResolver {
            host: "target.example",
            port: 80,
            answers: Err(()),
        };
        let closed = SafetyPolicy::new(failing, false, false);
        assert_eq!(
            closed.classify_url("http://target.example/"),
            (false, "resolve_failed_blocked".to_owned())
        );
        assert_eq!(
            closed.classify_url("http://target.example:bad/x"),
            (false, "resolve_failed_blocked".to_owned())
        );
        let opened = SafetyPolicy::new(resolver(&[]), false, true);
        assert_eq!(
            opened.classify_url("http://target.example:bad/x"),
            (true, "resolve_failed_allow".to_owned())
        );
    }

    #[test]
    fn redirect_metadata_and_http_version_match_source() {
        assert!(force_http_1_1("HTTP://target.example/a"));
        assert!(!force_http_1_1("https://target.example/a"));
        for code in [301, 302, 303, 307, 308] {
            assert!(is_redirect(code));
        }
        for code in [200, 300, 304, 306, 309] {
            assert!(!is_redirect(code));
        }
        let headers = vec![
            ("Location".to_owned(), "/first".to_owned()),
            ("content-type".to_owned(), "text/html".to_owned()),
            ("LOCATION".to_owned(), "/last".to_owned()),
        ];
        assert_eq!(location_of(&headers), Some("/last"));
    }

    #[test]
    fn redirect_join_matches_python_for_http_locations() {
        let base = "https://example.com/a/b";
        let cases = [
            ("../c?x=1", "https://example.com/c?x=1"),
            ("//other.example/x", "https://other.example/x"),
            ("?q=1", "https://example.com/a/b?q=1"),
            ("#frag", "https://example.com/a/b#frag"),
            ("/root", "https://example.com/root"),
            ("https://evil.test/x", "https://evil.test/x"),
        ];
        for (location, expected) in cases {
            assert_eq!(resolve_redirect(base, location).unwrap(), expected);
        }
        assert!(resolve_redirect("not a URL", "../x").is_err());
    }
}
