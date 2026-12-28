//! Which key a request to the agent API carries.

use std::net::Ipv4Addr;

use reqwest::Url;

use crate::env::Env;
use crate::http::{Redirect, Request};
use crate::js;

/// The installation's token belongs only to this machine's API or its Compose
/// service.
fn is_local(api_url: &str) -> bool {
    let Ok(url) = Url::parse(api_url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let loopback = |address: Ipv4Addr| address.is_loopback();
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none_or(str::is_empty)
        && (matches!(host, "localhost" | "[::1]")
            || host.parse().is_ok_and(loopback)
            || (host == "langgraph" && url.port() == Some(2024)))
}

/// The key for the API at this address. A remote one needs a key of its own.
pub fn api_key(env: &Env, api_url: &str) -> Option<String> {
    let names: &[&str] = if is_local(api_url) {
        &[
            "DECEPTICON_QUANTUM_API_TOKEN",
            "LANGGRAPH_API_KEY",
            "QUANTUM_AGENT_API_KEY",
        ]
    } else {
        &["DECEPTICON_QUANTUM_REMOTE_API_TOKEN"]
    };
    let values = names.iter().map(|name| env.text(name));
    values
        .map(|value| js::trim(&value).to_owned())
        .find(|value| !value.is_empty())
}

/// Adds the key. A redirect is not followed, so the key stays where it belongs.
pub fn with_api_key(request: Request, env: &Env, api_url: &str) -> Request {
    let request = request.redirect(Redirect::Manual);
    match api_key(env, api_url) {
        Some(key) => request.header("x-api-key", key),
        None => request,
    }
}

/// Whether two addresses have the same scheme, host and port.
pub(super) fn same_origin(one: &str, other: &str) -> bool {
    let origin = |url| Url::parse(url).map(|url| url.origin());
    matches!((origin(one), origin(other)), (Ok(one), Ok(other)) if one == other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_address_gets_only_its_own_key() {
        let env = Env::from_pairs([
            ("DECEPTICON_QUANTUM_API_TOKEN", " install "),
            ("LANGGRAPH_API_KEY", "alias"),
            ("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", "remote"),
        ]);
        for (url, key) in [
            ("http://127.0.0.1:2024", "install"),
            ("http://127.9.9.9", "install"),
            ("https://LOCALHOST", "install"),
            ("http://[::1]:2024/", "install"),
            ("http://langgraph:2024", "install"),
            ("http://langgraph:9999", "remote"),
            ("http://langgraph.evil.example:2024", "remote"),
            ("http://localhost.evil.example", "remote"),
            ("http://me@localhost:2024", "remote"),
            ("http://:secret@localhost:2024", "remote"),
            ("https://remote.example", "remote"),
            ("ftp://localhost", "remote"),
            ("no url", "remote"),
        ] {
            assert_eq!(api_key(&env, url).as_deref(), Some(key), "{url}");
        }
        env.set("DECEPTICON_QUANTUM_REMOTE_API_TOKEN", " ");
        assert_eq!(api_key(&env, "https://remote.example"), None);
        env.set("DECEPTICON_QUANTUM_API_TOKEN", " ");
        assert_eq!(api_key(&env, "http://[::1]").as_deref(), Some("alias"));
        env.remove("LANGGRAPH_API_KEY");
        assert_eq!(api_key(&env, "http://[::1]"), None);
        env.set("QUANTUM_AGENT_API_KEY", "second");
        assert_eq!(api_key(&env, "http://[::1]").as_deref(), Some("second"));
    }
}
