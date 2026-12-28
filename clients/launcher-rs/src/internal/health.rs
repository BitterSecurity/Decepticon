//! Checks that the services answer on the ports they publish to the host.

mod quantum;
#[cfg(test)]
mod tests;

use std::time::Duration;

pub use quantum::{diagnose_quantum_and_kg, probe_host_sandbox, probe_skillogy};

use super::config::{self, Env};
use super::engagement::API_TOKEN_ENV;
use super::platform::go::{Context, Error, Result, getenv, quote};
use super::platform::gojson::{self, go_struct};
use super::platform::http::{HttpClient, Request, Response};
use super::ui;

pub const DEFAULT_LANGGRAPH_PORT: &str = "2024";
pub const DEFAULT_NEO4J_HTTP_PORT: &str = "7474";
pub const MAX_CATALOG_BYTES: usize = 1 << 20;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to keep trying, and how long to pause between two tries.
#[derive(Debug, Clone, Copy)]
struct Patience {
    timeout: Duration,
    poll: Duration,
}

const LANGGRAPH: Patience = Patience::seconds(60);
impl Patience {
    const fn seconds(timeout: u64) -> Self {
        Self {
            timeout: Duration::from_secs(timeout),
            poll: Duration::from_secs(2),
        }
    }

    /// `DECEPTICON_STARTUP_TIMEOUT_SECONDS` is for machines where compiling the
    /// graph takes longer.
    fn adjusted(self) -> Self {
        let seconds = getenv("DECEPTICON_STARTUP_TIMEOUT_SECONDS").parse::<i64>();
        let timeout = seconds
            .ok()
            .and_then(|seconds| u64::try_from(seconds).ok())
            .filter(|seconds| *seconds > 0)
            .map_or(self.timeout, Duration::from_secs);
        Self { timeout, ..self }
    }
}

/// Whole seconds as Go prints a duration.
fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    let seconds = seconds % 60;
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m{seconds}s"),
        _ => format!("{hours}h{minutes}m{seconds}s"),
    }
}

/// Repeats the probe until it succeeds or the startup timeout is over.
pub fn wait_for_readiness(
    parent: &Context,
    probe: impl FnMut(&Context) -> Result<()>,
) -> Result<()> {
    wait_within(LANGGRAPH.adjusted(), parent, probe)
}

fn wait_within(
    patience: Patience,
    parent: &Context,
    mut probe: impl FnMut(&Context) -> Result<()>,
) -> Result<()> {
    let ctx = parent.with_timeout(patience.timeout);
    let mut last = None;
    loop {
        let Err(err) = probe(&ctx) else {
            return Ok(());
        };
        // A probe that the timeout cut off says less than the one before it.
        let last = match last.take().filter(|_| ctx.err().is_some()) {
            Some(earlier) => last.insert(earlier),
            None => last.insert(err),
        };
        if ctx.sleep(patience.poll).is_err() {
            let timeout = duration_text(patience.timeout);
            return Err(Error::with_kind(
                last.kind(),
                format!(
                    "LangGraph readiness timed out after {timeout}; last observation: {last}; inspect the selected consumer route and `decepticon doctor --json`"
                ),
            ));
        }
    }
}

/// The host port of a service. As in Compose, the process environment wins
/// over `.env`, and an empty value there selects the default.
fn published_port(env: &Env, key: &str, fallback: &str) -> Result<u16> {
    let port = match std::env::var_os(key) {
        Some(value) if value.is_empty() => fallback.to_string(),
        Some(value) => value.to_string_lossy().into_owned(),
        None => config::get(env, key, fallback),
    };
    let number = port.parse::<u16>().ok().filter(|number| *number > 0);
    number.ok_or_else(|| {
        Error::new(format!(
            "invalid {key} {}: expected an integer from 1 to 65535",
            quote(&port)
        ))
    })
}

fn local_client() -> HttpClient {
    HttpClient::new(REQUEST_TIMEOUT).without_redirects()
}

/// The token of the agent API. As in Compose, the process environment wins.
fn quantum_api_token(env: &Env) -> String {
    let token = match std::env::var_os(API_TOKEN_ENV) {
        Some(token) => token.to_string_lossy().into_owned(),
        None => config::get(env, API_TOKEN_ENV, ""),
    };
    token.trim().to_owned()
}

fn with_token(request: Request, token: &str) -> Request {
    match token {
        "" => request,
        token => request.header("x-api-key", token),
    }
}

/// One try of what [`check_langgraph`] waits for.
pub fn probe_langgraph(ctx: &Context, env: &Env) -> Result<()> {
    let port = published_port(env, "LANGGRAPH_PORT", DEFAULT_LANGGRAPH_PORT)
        .map_err(|err| Error::new(format!("LangGraph {err}")))?;
    let base = format!("http://127.0.0.1:{port}");
    let token = quantum_api_token(env);
    langgraph_request(ctx, "GET", &base, "/ok", |url| {
        with_token(Request::get(url), &token)
    })?;
    let path = "/assistants/search";
    let response = langgraph_request(ctx, "POST", &base, path, |url| {
        let request = Request::post(url, r#"{"graph_id":"decepticon","limit":1}"#)
            .header("Content-Type", "application/json");
        with_token(request, &token)
    })?;
    let endpoint = format!("{base}{path}");
    let body = response.read_all().map_err(|err| {
        err.wrap(format!(
            "LangGraph assistant catalog read failed ({endpoint})"
        ))
    })?;
    validate_assistant_catalog(body)
        .map_err(|err| Error::with_kind(err.kind(), format!("LangGraph {err} ({endpoint})")))
}

fn langgraph_request(
    ctx: &Context,
    method: &str,
    base: &str,
    path: &str,
    request: impl FnOnce(&str) -> Request,
) -> Result<Response> {
    let endpoint = format!("{base}{path}");
    // Only the catalog's body matters.
    let limit = if method == "GET" {
        0
    } else {
        MAX_CATALOG_BYTES + 1
    };
    let response = local_client()
        .send(ctx, &request(&endpoint), limit)
        .map_err(|failure| {
            let err = Error::from(failure);
            err.wrap(format!(
                "LangGraph host request failed ({method} {endpoint})"
            ))
        })?;
    if response.status != 200 {
        let status = response.status;
        return Err(Error::new(format!(
            "LangGraph {path} returned HTTP {status} ({endpoint})"
        )));
    }
    Ok(response)
}

go_struct! {
    struct Assistant {
        graph_id: String = "GraphID", "graph_id";
    }
}

/// The probes from the host and from the CLI's container share this check.
pub fn validate_assistant_catalog(body: &[u8]) -> Result<()> {
    if body.len() > MAX_CATALOG_BYTES {
        return Err(Error::new(format!(
            "assistant catalog exceeds {MAX_CATALOG_BYTES} bytes"
        )));
    }
    let assistants: Vec<Assistant> =
        gojson::unmarshal(body).map_err(|err| err.wrap("invalid assistant catalog"))?;
    if assistants.iter().any(|one| one.graph_id == "decepticon") {
        return Ok(());
    }
    Err(Error::new(
        "/ok responds but decepticon assistant is not registered",
    ))
}

/// Tells the user about the wait for the agent. Compose already waited for the
/// containers themselves.
pub fn wait_for_services(ctx: &Context, probe: impl FnMut(&Context) -> Result<()>) -> Result<()> {
    ui::info("Verifying agent stack...");
    if let Err(err) = wait_for_readiness(ctx, probe) {
        ui::error(&err.to_string());
        return Err(err);
    }
    ui::success("Agent stack ready");
    Ok(())
}
