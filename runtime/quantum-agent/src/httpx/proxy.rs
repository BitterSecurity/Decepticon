//! Environment proxies, chosen the way `httpx` chooses them.

use base64::Engine;
use quantum_agent_harness::prelude::Fail;

use super::{Header, Url};
use crate::python_tool::python_error;

pub(super) struct Proxy {
    pub(super) url: Url,
    pub(super) headers: Vec<Header>,
}

struct Pattern {
    scheme: String,
    host: String,
    port: Option<i64>,
}

/// Patterns from most to least specific; `None` means a direct connection.
#[derive(Default)]
pub(super) struct Proxies(Vec<(Pattern, Option<Proxy>)>);

/// Python `urllib.request.getproxies_environment()`.
fn environment(env: &[(String, String)]) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    let mut put = |name: String, value: &str| {
        found.retain(|(key, _)| *key != name);
        if !value.is_empty() {
            found.push((name, value.into()));
        }
    };
    let split = |name: &str| {
        let at = name.len().checked_sub(6).filter(|at| *at > 0)?;
        let (head, tail) = (name.get(..at)?, name.get(at..)?);
        tail.eq_ignore_ascii_case("_proxy")
            .then(|| (head.to_lowercase(), tail == "_proxy"))
    };
    for (name, value) in env.iter().filter(|(_, value)| !value.is_empty()) {
        if let Some((scheme, _)) = split(name) {
            put(scheme, value);
        }
    }
    if env.iter().any(|(name, _)| name == "REQUEST_METHOD") {
        put("http".into(), "");
    }
    for (name, value) in env {
        if let Some((scheme, true)) = split(name) {
            put(scheme, value);
        }
    }
    found
}

fn no_proxy_pattern(host: &str) -> String {
    let address = host.split('/').next().unwrap_or(host);
    if host.contains("://") {
        host.into()
    } else if address.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("all://[{host}]")
    } else if address.parse::<std::net::Ipv4Addr>().is_ok()
        || host.eq_ignore_ascii_case("localhost")
    {
        format!("all://{host}")
    } else {
        format!("all://*{host}")
    }
}

impl Pattern {
    fn parse(text: &str) -> Result<Self, Fail> {
        let url = Url::parse(text)?;
        Ok(Self {
            scheme: if url.scheme == "all" {
                String::new()
            } else {
                url.scheme
            },
            host: if url.host == "*" {
                String::new()
            } else {
                url.host
            },
            port: url.port,
        })
    }

    fn matches(&self, url: &Url) -> bool {
        let host = if let Some(domain) = self.host.strip_prefix("*.") {
            url.host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.'))
        } else if let Some(domain) = self.host.strip_prefix('*') {
            url.host
                .strip_suffix(domain)
                .is_some_and(|rest| rest.is_empty() || rest.len() > 1 && rest.ends_with('.'))
        } else {
            self.host.is_empty() || self.host == url.host
        };
        host && (self.scheme.is_empty() || self.scheme == url.scheme)
            && (self.port.is_none() || self.port == url.port)
    }

    fn priority(&self) -> (bool, std::cmp::Reverse<usize>, std::cmp::Reverse<usize>) {
        (
            self.port.is_none(),
            std::cmp::Reverse(self.host.chars().count()),
            std::cmp::Reverse(self.scheme.len()),
        )
    }
}

impl Proxy {
    fn parse(text: &str) -> Result<Self, Fail> {
        let url = Url::parse(text)?;
        if url.scheme.starts_with("socks5") {
            return Err(python_error(
                "ImportError",
                "Using SOCKS proxy, but the 'socksio' package is not installed. Make sure to install httpx using `pip install httpx[socks]`.",
            ));
        }
        if !matches!(url.scheme.as_str(), "http" | "https") {
            let message = format!("Unknown scheme for proxy URL {}", url.repr());
            return Err(python_error("ValueError", message));
        }
        let headers = url.credentials().map(|(user, password)| {
            let token = base64::engine::general_purpose::STANDARD
                .encode(format!("{user}:{password}").as_bytes());
            (
                b"Proxy-Authorization".to_vec(),
                format!("Basic {token}").into_bytes(),
            )
        });
        Ok(Self {
            url,
            headers: headers.into_iter().collect(),
        })
    }
}

impl Proxies {
    pub(super) fn from_env(env: Vec<(String, String)>) -> Result<Self, Fail> {
        let found = environment(&env);
        let get = |name: &str| {
            found
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
        };
        let mut mounts: Vec<(Pattern, Option<Proxy>)> = Vec::new();
        let excluded: Vec<&str> = get("no")
            .map(|hosts| hosts.split(',').map(str::trim).collect())
            .unwrap_or_default();
        if excluded.contains(&"*") {
            return Ok(Self::default());
        }
        for scheme in ["http", "https", "all"] {
            if let Some(value) = get(scheme) {
                let url = if value.contains("://") {
                    value.clone()
                } else {
                    format!("http://{value}")
                };
                let pattern = Pattern::parse(&format!("{scheme}://"))?;
                mounts.push((pattern, Some(Proxy::parse(&url)?)));
            }
        }
        for host in excluded.into_iter().filter(|host| !host.is_empty()) {
            mounts.push((Pattern::parse(&no_proxy_pattern(host))?, None));
        }
        mounts.sort_by_key(|(pattern, _)| pattern.priority());
        Ok(Self(mounts))
    }

    pub(super) fn find(&self, url: &Url) -> Option<&Proxy> {
        self.0
            .iter()
            .find(|(pattern, _)| pattern.matches(url))
            .and_then(|(_, proxy)| proxy.as_ref())
    }
}
