//! HTTP fetching inside an admitted OpenShell sandbox.

use std::future::Future;
use std::net::ToSocketAddrs;
use std::pin::Pin;
use std::time::Duration;

use wreq::dns::{Addrs, Name, Resolve, Resolving};
use wreq::redirect::Policy as RedirectPolicy;
use wreq_util::{Emulation, Platform, Profile};

use crate::safety::{
    DnsResolver, SafetyPolicy, allow_private_default, force_http_1_1, ip_blocked, is_redirect,
    location_of, resolve_redirect,
};

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub struct FetchOutcome {
    pub response: HttpResponse,
    pub final_url: String,
    pub requests_made: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    InvalidUrl(String),
    OutOfScope(String),
    SsrfBlocked(String),
    SsrfRedirectBlocked(String),
    InvalidRedirect(String),
    Network(String),
    TooManyRedirects,
}

pub trait HttpGet {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>>;
}

pub async fn fetch_following<G: HttpGet, R: DnsResolver>(
    getter: &G,
    policy: &SafetyPolicy<R>,
    scope_check: Option<&dyn Fn(&str) -> bool>,
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
    max_redirects: usize,
) -> Result<FetchOutcome, FetchError> {
    let mut current = canonical_url(url)?;
    check_url(policy, scope_check, &current, false)?;
    for request_index in 0..=max_redirects {
        let response = getter
            .get(&current, headers, timeout)
            .await
            .map_err(FetchError::Network)?;
        if is_redirect(response.status)
            && let Some(location) =
                location_of(&response.headers).filter(|location| !location.is_empty())
        {
            let next = resolve_redirect(&current, location)
                .map_err(|error| FetchError::InvalidRedirect(error.to_string()))?;
            let next = canonical_url(&next)?;
            check_url(policy, scope_check, &next, true)?;
            current = next;
            continue;
        }
        return Ok(FetchOutcome {
            response,
            final_url: current,
            requests_made: request_index + 1,
        });
    }
    Err(FetchError::TooManyRedirects)
}

fn canonical_url(url: &str) -> Result<String, FetchError> {
    url::Url::parse(url)
        .map(|parsed| parsed.to_string())
        .map_err(|error| FetchError::InvalidUrl(error.to_string()))
}

fn check_url<R: DnsResolver>(
    policy: &SafetyPolicy<R>,
    scope_check: Option<&dyn Fn(&str) -> bool>,
    url: &str,
    redirect: bool,
) -> Result<(), FetchError> {
    if scope_check.is_some_and(|check| !check(url)) {
        return Err(FetchError::OutOfScope(url.to_owned()));
    }
    let (allowed, reason) = policy.classify_url(url);
    if !allowed {
        return Err(if redirect {
            FetchError::SsrfRedirectBlocked(reason)
        } else {
            FetchError::SsrfBlocked(reason)
        });
    }
    Ok(())
}

pub struct WreqHttpGet {
    client: wreq::Client,
    allow_private: bool,
}

struct GuardedResolver {
    allow_private: bool,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let allow_private = self.allow_private;
        Box::pin(async move {
            let addresses = tokio::task::spawn_blocking(move || {
                (host.as_str(), 0)
                    .to_socket_addrs()
                    .map(|addresses| addresses.collect::<Vec<_>>())
            })
            .await
            .map_err(std::io::Error::other)??;
            if !allow_private && addresses.iter().any(|address| ip_blocked(address.ip())) {
                return Err(
                    std::io::Error::other("resolved address is private or reserved").into(),
                );
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

impl WreqHttpGet {
    pub fn new(impersonate: &str) -> Result<Self, String> {
        Self::with_private_addresses(impersonate, allow_private_default())
    }

    pub fn with_private_addresses(impersonate: &str, allow_private: bool) -> Result<Self, String> {
        let (profile, platform) = match impersonate {
            "safari" => (Profile::Safari26_4, Platform::MacOS),
            "safari_ios" => (Profile::SafariIos26_2, Platform::IOS),
            "chrome" => (Profile::Chrome149, Platform::Windows),
            "chrome_android" => (Profile::Chrome149, Platform::Android),
            "edge" => (Profile::Edge148, Platform::Windows),
            "firefox" => (Profile::Firefox151, Platform::Windows),
            _ => return Err(format!("unsupported browser profile: {impersonate}")),
        };
        let emulation = Emulation::builder()
            .profile(profile)
            .platform(platform)
            .build();
        let mut builder = wreq::Client::builder()
            .emulation(emulation)
            .cookie_store(true)
            .redirect(RedirectPolicy::none())
            .dns_resolver(GuardedResolver { allow_private });
        if !allow_private {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            allow_private,
        })
    }
}

impl HttpGet for WreqHttpGet {
    fn get<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [(String, String)],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let parsed = url::Url::parse(url).map_err(|error| error.to_string())?;
            if !self.allow_private
                && match parsed.host() {
                    Some(url::Host::Ipv4(ip)) => ip_blocked(ip.into()),
                    Some(url::Host::Ipv6(ip)) => ip_blocked(ip.into()),
                    _ => false,
                }
            {
                return Err("literal address is private or reserved".into());
            }
            let mut request = self.client.get(url).timeout(timeout);
            if force_http_1_1(url) {
                request = request.version(wreq::Version::HTTP_11);
            }
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = request.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            let body = response.text().await.map_err(|error| error.to_string())?;
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{GuardedResolver, Name, Resolve};

    #[tokio::test]
    async fn unmanaged_resolver_rejects_loopback_dns_answer() {
        let error = GuardedResolver {
            allow_private: false,
        }
        .resolve(Name::from("localhost"))
        .await
        .err()
        .expect("loopback DNS answer must be rejected");
        assert_eq!(error.to_string(), "resolved address is private or reserved");
    }
}
