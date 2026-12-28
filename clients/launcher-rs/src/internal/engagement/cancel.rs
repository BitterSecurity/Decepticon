//! Finds and cancels an engagement's active run through the LangGraph API.

use super::auth::with_api_token;
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::gojson::go_struct;
use crate::internal::platform::http::{HttpClient, Request};

const REPLY_LIMIT: usize = 4 << 20;
const REFUSAL_LIMIT: usize = 2048;

/// One run of an engagement's thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunHandle {
    pub run_id: String,
    pub status: String,
    pub assistant: String,
}

go_struct! {
    struct RunRow {
        run_id: String = "RunID", "run_id";
        status: String = "Status", "status";
        assistant: String = "Assistant", "assistant_id";
    }
}

/// The newest run that can still be cancelled, or `None` when nothing runs.
pub fn find_active_run(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    thread_id: &str,
) -> Result<Option<RunHandle>, Error> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/threads/{thread_id}/runs?limit=10");
    let response = client
        .send(ctx, &with_api_token(Request::get(url)), REPLY_LIMIT)
        .map_err(|failure| failure.named("run list"))?;
    response.require_ok("run list")?;
    let runs: Vec<RunRow> = response
        .decode()
        .map_err(|error| error.wrap("run list reply"))?;
    let cancellable = |run: &RunRow| matches!(&*run.status, "pending" | "running" | "cancelling");
    // The API lists the newest run first.
    let active = runs.into_iter().find(cancellable);
    Ok(active.map(|run| RunHandle {
        run_id: run.run_id,
        status: run.status,
        assistant: run.assistant,
    }))
}

/// Cancels one run. The API answers 202 when the cancellation is queued.
pub fn cancel_run(
    ctx: &Context,
    client: &HttpClient,
    base_url: &str,
    thread_id: &str,
    run_id: &str,
) -> Result<(), Error> {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/threads/{thread_id}/runs/{run_id}/cancel");
    let response = client
        .send(ctx, &with_api_token(Request::post(url, "")), REFUSAL_LIMIT)
        .map_err(|failure| failure.named("run cancel"))?;
    if matches!(response.status, 200 | 202 | 204) {
        return Ok(());
    }
    Err(Error::new(format!(
        "run cancel returned HTTP {}: {}",
        response.status,
        response.text().trim()
    )))
}
