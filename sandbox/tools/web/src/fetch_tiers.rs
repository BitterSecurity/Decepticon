use crate::phase0::{self, Phase0Client, Phase0Result};
use crate::reporting::{Attempt, FetchResult, safety_error, safety_refusal};
use crate::safety::{DnsResolver, SafetyPolicy};
use crate::scheduler::{self, GridClient, GridOptions, GridOutcome};
use crate::url_transforms::TransformError;
use crate::waf_detector::ProfileCatalog;

/// Phase 0 success is terminal. A grid outcome retains progress for a later
/// browser fallback, which this unit does not execute.
pub enum FetchTiersOutcome {
    Phase0(Box<FetchResult>),
    Grid(Box<GridOutcome>),
}

impl FetchTiersOutcome {
    pub fn result(&self) -> FetchResult {
        match self {
            Self::Phase0(result) => (**result).clone(),
            Self::Grid(outcome) => outcome.result(),
        }
    }

    pub fn browser_allowed(&self) -> bool {
        match self {
            Self::Phase0(_) => false,
            Self::Grid(outcome) => outcome.browser_allowed,
        }
    }
}

fn phase0_attempt(url: &str, attempt: phase0::Phase0Attempt) -> Attempt {
    let safety_error = safety_error(&attempt.note).then(|| attempt.note.clone());
    Attempt {
        phase: "phase0".to_owned(),
        executor: attempt.route,
        url: url.to_owned(),
        url_transform: "-".to_owned(),
        impersonate: None,
        referer: String::new(),
        status: attempt.status,
        body_size: attempt.bytes,
        verdict: if attempt.ok { "strong_ok" } else { "blocked" }.to_owned(),
        reasons: if attempt.note.is_empty() {
            Vec::new()
        } else {
            vec![attempt.note]
        },
        elapsed_s: 0.0,
        error: safety_error,
    }
}

fn route_error(url: &str, error: &str) -> Attempt {
    let (kind, message) = error.split_once(':').unwrap_or(("Error", error));
    Attempt {
        phase: "phase0".to_owned(),
        executor: "phase0".to_owned(),
        url: url.to_owned(),
        url_transform: "original".to_owned(),
        impersonate: None,
        referer: String::new(),
        status: 0,
        body_size: 0,
        verdict: "unknown".to_owned(),
        reasons: Vec::new(),
        elapsed_s: 0.0,
        error: Some(format!(
            "{kind}:{}",
            message.chars().take(120).collect::<String>()
        )),
    }
}

fn phase0_success(
    catalog: &ProfileCatalog,
    url: &str,
    phase0: Phase0Result,
    attempts: Vec<Attempt>,
) -> FetchResult {
    let mut trace = Vec::new();
    if let Some(warning) = scheduler::profile_warning(catalog, url) {
        trace.push(warning);
    }
    trace.extend(attempts);
    FetchResult {
        ok: true,
        content: phase0.content,
        final_url: phase0.final_url,
        verdict: "strong_ok".to_owned(),
        profile_used: Some(format!("phase0:{}", phase0.platform)),
        trace,
        summary: format!(
            "Phase 0 official route: {}:{}",
            phase0.platform,
            phase0.route.as_deref().unwrap_or("None")
        ),
        planned_attempts: 0,
        executed_attempts: 0,
        grid_exhausted: false,
        stop_reason: "success".to_owned(),
        untried_routes: Vec::new(),
        needs_agent_browser: false,
    }
}

/// Keep the entry RoE gate ahead of Phase 0. The scope predicate must be pure:
/// on fall-through `run_grid` checks the original URL again before curl work.
pub async fn run_phase0_then_grid<P, G, R>(
    phase0_client: &P,
    grid_client: &G,
    catalog: &ProfileCatalog,
    policy: &SafetyPolicy<R>,
    url: &str,
    options: &GridOptions<'_>,
    scope_check: Option<&(dyn Fn(&str) -> bool + Sync)>,
) -> Result<FetchTiersOutcome, TransformError>
where
    P: Phase0Client,
    G: GridClient,
    R: DnsResolver + Sync,
{
    if scope_check.is_some_and(|check| !check(url)) {
        return Ok(FetchTiersOutcome::Grid(Box::new(scheduler::entry_refused(
            catalog, url,
        ))));
    }

    let mut attempts = Vec::new();
    match phase0::route(phase0_client, policy, scope_check, url, options.timeout).await {
        Ok(Some(result)) => {
            attempts.extend(
                result
                    .attempts
                    .iter()
                    .cloned()
                    .map(|a| phase0_attempt(url, a)),
            );
            if result.ok {
                return Ok(FetchTiersOutcome::Phase0(Box::new(phase0_success(
                    catalog, url, result, attempts,
                ))));
            }
        }
        Ok(None) => {}
        Err(error) => attempts.push(route_error(url, &error)),
    }

    let mut outcome = scheduler::run_grid(grid_client, catalog, url, options, scope_check).await?;
    let insert_at = usize::from(catalog.load_warning.is_some());
    outcome
        .progress
        .trace
        .splice(insert_at..insert_at, attempts);
    if safety_refusal(&outcome.progress.trace) {
        outcome.browser_allowed = false;
    }
    Ok(FetchTiersOutcome::Grid(Box::new(outcome)))
}

#[cfg(test)]
mod tests {
    use super::route_error;

    #[test]
    fn route_exception_truncates_message_to_120_codepoints() {
        let message = "한".repeat(121);
        let attempt = route_error("https://[x]/", &format!("ValueError:{message}"));
        assert_eq!(
            attempt.error,
            Some(format!("ValueError:{}", "한".repeat(120)))
        );
        assert_eq!(attempt.url_transform, "original");
        assert_eq!(attempt.verdict, "unknown");
    }
}
