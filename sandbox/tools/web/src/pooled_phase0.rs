//! HTTP and yt-dlp adapters for Phase 0 routes. The subprocess path checks
//! the managed-session marker and relies on the caller's OpenShell policy.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use crate::phase0::{
    HttpRequest, HttpResponse, Phase0Client, YtDlpError, YtDlpOutput, YtDlpRequest,
};
use crate::safety::{DnsResolver, SafetyPolicy, kernel_enforced, public_web_session};
use crate::session_pool::{RequestSpec, SessionPool};
use crate::transport::error_text;
use crate::yt_dlp;

pub struct PooledPhase0Client<'a, R> {
    pool: &'a SessionPool,
    policy: &'a SafetyPolicy<R>,
    scope_check: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
    max_redirects: usize,
}

impl<'a, R> PooledPhase0Client<'a, R> {
    pub fn new(
        pool: &'a SessionPool,
        policy: &'a SafetyPolicy<R>,
        scope_check: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
        max_redirects: usize,
    ) -> Self {
        Self {
            pool,
            policy,
            scope_check,
            max_redirects,
        }
    }
}

impl<R: DnsResolver + Sync> Phase0Client for PooledPhase0Client<'_, R> {
    fn public_web_dns_guarded(&self) -> bool {
        self.policy.is_public_web()
    }

    fn get<'a>(
        &'a self,
        request: HttpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let headers: Vec<_> = request
                .headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            let outcome = self
                .pool
                .request(
                    self.policy,
                    self.scope_check,
                    RequestSpec {
                        url: request.url,
                        profile: request.impersonate,
                        referer: None,
                        headers: &headers,
                        timeout: request.timeout,
                        max_redirects: self.max_redirects,
                    },
                )
                .await
                .map_err(error_text)?;
            Ok(HttpResponse {
                status: i64::from(outcome.response.status),
                text: outcome.response.body,
            })
        })
    }

    fn yt_dlp<'a>(
        &'a self,
        request: YtDlpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<YtDlpOutput, YtDlpError>> + Send + 'a>> {
        Box::pin(async move {
            if public_web_session() || self.policy.is_public_web() {
                return Err(YtDlpError::Exception(
                    "yt-dlp is unavailable in public web sessions".to_owned(),
                ));
            }
            if self.scope_check.is_some_and(|check| !check(request.url)) {
                return Err(YtDlpError::Exception(format!(
                    "roe_out_of_scope:{}",
                    request.url
                )));
            }
            let (allowed, reason) = self.policy.classify_url(request.url);
            if !allowed {
                return Err(YtDlpError::Exception(format!("ssrf_blocked:{reason}")));
            }
            if !kernel_enforced() {
                return Err(YtDlpError::Exception(
                    "yt-dlp requires an admitted OpenShell session".to_owned(),
                ));
            }
            yt_dlp::run(Path::new("yt-dlp"), request).await
        })
    }
}
