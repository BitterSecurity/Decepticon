//! HTTP transport for Phase 0 routes, intended for an admitted sandbox.

use std::future::Future;
use std::pin::Pin;

use crate::phase0::{
    HttpRequest, HttpResponse, Phase0Client, YtDlpError, YtDlpOutput, YtDlpRequest,
};
use crate::safety::{DnsResolver, SafetyPolicy};
use crate::session_pool::{RequestSpec, SessionPool};
use crate::transport::error_text;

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
        _request: YtDlpRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<YtDlpOutput, YtDlpError>> + Send + 'a>> {
        Box::pin(async {
            Err(YtDlpError::Exception(
                "yt-dlp unavailable in Rust HTTP adapter".to_owned(),
            ))
        })
    }
}
