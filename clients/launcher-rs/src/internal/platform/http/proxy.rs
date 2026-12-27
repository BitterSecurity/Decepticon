use reqwest::{ClientBuilder, NoProxy, Proxy, Url};

use crate::internal::platform::go::getenv;
use crate::internal::platform::goaddr::parse_addr;

/// Applies `http.ProxyFromEnvironment`, which knows fewer variables than reqwest.
/// A request that is redirected keeps the proxy of the first URL.
pub fn configure(builder: ClientBuilder, url: &Url) -> reqwest::Result<ClientBuilder> {
    let builder = builder.no_proxy();
    let Some(proxy) = proxy_for(url) else {
        return Ok(builder);
    };
    let except = NoProxy::from_string(&first_env(["NO_PROXY", "no_proxy"]));
    Ok(builder.proxy(Proxy::all(proxy)?.no_proxy(except)))
}

fn first_env(names: [&str; 2]) -> String {
    let [upper, lower] = names.map(getenv);
    if upper.is_empty() { lower } else { upper }
}

/// Never a proxy for this computer, and no plain-HTTP proxy inside a CGI script,
/// where a request header can set the variable.
fn proxy_for(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_matches(['[', ']']);
    let loopback = parse_addr(host).is_ok_and(|(ip, _)| ip.is_loopback());
    if host == "localhost" || loopback {
        return None;
    }
    let proxy = if url.scheme() == "https" {
        first_env(["HTTPS_PROXY", "https_proxy"])
    } else if getenv("REQUEST_METHOD").is_empty() {
        first_env(["HTTP_PROXY", "http_proxy"])
    } else {
        String::new()
    };
    (!proxy.is_empty()).then_some(proxy)
}
