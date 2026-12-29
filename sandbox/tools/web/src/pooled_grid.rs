//! Session-pool transport for curl and Phase 0, intended for an admitted sandbox.

use std::future::Future;
use std::pin::Pin;

use crate::fetch_tiers::{FetchTiersOutcome, run_phase0_then_grid};
use crate::pooled_phase0::PooledPhase0Client;
use crate::safety::{DnsResolver, SafetyPolicy};
use crate::scheduler::{CurlRequest, GridClient, GridOptions, GridOutcome, GridResponse, run_grid};
use crate::session_pool::{RequestSpec, SessionPool};
use crate::transport::{FetchOutcome, error_text};
use crate::url_transforms::TransformError;
use crate::waf_detector::ProfileCatalog;

struct PooledGridClient<'a, R> {
    pool: &'a SessionPool,
    policy: &'a SafetyPolicy<R>,
    scope_check: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
    max_redirects: usize,
}

impl<R: DnsResolver + Sync> GridClient for PooledGridClient<'_, R> {
    fn request<'a>(
        &'a self,
        request: CurlRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Option<GridResponse>, String>> + Send + 'a>> {
        Box::pin(async move {
            let outcome = self
                .pool
                .request(
                    self.policy,
                    self.scope_check,
                    RequestSpec {
                        url: request.url,
                        profile: request.impersonate,
                        referer: Some(request.referer),
                        headers: &[],
                        timeout: request.timeout,
                        max_redirects: self.max_redirects,
                    },
                )
                .await
                .map_err(error_text)?;
            Ok(Some(grid_response(outcome)))
        })
    }

    fn warmup<'a>(
        &'a self,
        url: &'a str,
        impersonate: &'a str,
        timeout: std::time::Duration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.pool
                .warmup(
                    self.policy,
                    self.scope_check,
                    url,
                    impersonate,
                    timeout,
                    self.max_redirects,
                )
                .await;
        })
    }
}

fn grid_response(outcome: FetchOutcome) -> GridResponse {
    GridResponse {
        status: outcome.response.status.into(),
        text: outcome.response.body,
        raw_content: Some(outcome.response.raw_content),
        headers: outcome.response.headers,
        cookies: outcome.response.cookies,
        url: crate::reporting::ResponseUrl::Text(outcome.final_url),
    }
}

/// Execute the curl tier through a session pool with one shared RoE predicate.
pub async fn run_pooled_grid<R: DnsResolver + Sync>(
    pool: &SessionPool,
    policy: &SafetyPolicy<R>,
    catalog: &ProfileCatalog,
    url: &str,
    options: &GridOptions<'_>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    max_redirects: usize,
) -> Result<GridOutcome, TransformError> {
    let client = PooledGridClient {
        pool,
        policy,
        scope_check,
        max_redirects,
    };
    run_grid(&client, catalog, url, options, scope_check).await
}

/// Run the Phase 0 HTTP routes before the curl grid through one session pool.
/// The Phase 0 client reports yt-dlp as unavailable until a confined process
/// adapter is supplied; this entry point does not execute browser fallback.
pub async fn run_pooled_fetch_tiers<R: DnsResolver + Sync>(
    pool: &SessionPool,
    policy: &SafetyPolicy<R>,
    catalog: &ProfileCatalog,
    url: &str,
    options: &GridOptions<'_>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
    max_redirects: usize,
) -> Result<FetchTiersOutcome, TransformError> {
    let phase0_client = PooledPhase0Client::new(pool, policy, scope_check, max_redirects);
    let grid_client = PooledGridClient {
        pool,
        policy,
        scope_check,
        max_redirects,
    };
    run_phase0_then_grid(
        &phase0_client,
        &grid_client,
        catalog,
        policy,
        url,
        options,
        scope_check,
    )
    .await
}
