//! The SDK's `AsyncCaller`: at most four concurrent requests, each retried with
//! randomized exponential backoff (p-retry).

use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::error::{Error, Result};
use crate::http::{Http, Request, Response};
use crate::signal::AbortSignal;

const MAX_CONCURRENCY: usize = 4;
const MAX_RETRIES: u32 = 4;
const NO_RETRY: [u16; 11] = [400, 401, 402, 403, 404, 405, 406, 407, 408, 409, 422];

#[derive(Clone)]
pub struct AsyncCaller {
    http: Http,
    slots: Rc<Semaphore>,
}

impl AsyncCaller {
    pub fn new(http: Http) -> Self {
        Self {
            http,
            slots: Rc::new(Semaphore::new(MAX_CONCURRENCY)),
        }
    }

    /// Resolves with a successful response, once its headers arrive.
    pub async fn fetch(&self, request: Request, signal: &AbortSignal) -> Result<Response> {
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|_| Error::new("Request queue closed"))?;
        retry(|| attempt(&self.http, request.clone(), signal)).await
    }
}

async fn attempt(http: &Http, request: Request, signal: &AbortSignal) -> Result<Response> {
    let response = http.fetch(request, signal).await?;
    if response.ok() {
        return Ok(response);
    }
    let status = response.status();
    let fallback = response.status_text();
    let body = response.text().await.unwrap_or(fallback);
    Err(Error {
        status: Some(status),
        ..Error::new(format!("HTTP {status}: {body}"))
    })
}

async fn retry<T, F: Future<Output = Result<T>>>(mut work: impl FnMut() -> F) -> Result<T> {
    let mut consumed = 0;
    loop {
        let error = match work().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let error = final_error(error)?;
        if consumed >= MAX_RETRIES || error.name == "TypeError" {
            return Err(error);
        }
        let delay = (random() + 1.0) * 1000.0 * f64::from(2_u32.pow(consumed));
        tokio::time::sleep(Duration::from_millis(delay.round() as u64)).await;
        consumed += 1;
    }
}

/// `Err` for failures the SDK never retries; `Ok` hands a retryable one back.
fn final_error(error: Error) -> Result<Error> {
    let message = &error.message;
    if ["Cancel", "TimeoutError", "AbortError"]
        .iter()
        .any(|prefix| message.starts_with(prefix))
    {
        return Err(error);
    }
    if [
        "ECONNREFUSED",
        "fetch failed",
        "Failed to fetch",
        "NetworkError",
    ]
    .iter()
    .any(|text| message.contains(text))
    {
        return Err(Error::named(
            "ConnectionError",
            format!(
                "Unable to connect to LangGraph server. Please ensure the server is running and accessible. Original error: {message}"
            ),
        ));
    }
    if error
        .status
        .is_some_and(|status| NO_RETRY.contains(&status))
    {
        return Err(error);
    }
    Ok(error)
}

/// `Math.random()` for retry jitter only, never for secrets.
pub fn random() -> f64 {
    let bits = RandomState::new().build_hasher().finish() >> 11;
    bits as f64 / (1_u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::time::Instant;

    async fn attempts(error: Error) -> (u32, Error, Duration) {
        let calls = Cell::new(0);
        let start = Instant::now();
        let result: Result<()> = retry(|| {
            calls.set(calls.get() + 1);
            let error = error.clone();
            async { Err(error) }
        })
        .await;
        (
            calls.get(),
            result.expect_err("every attempt fails"),
            start.elapsed(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn server_errors_retry_four_times_with_backoff() {
        let failure = Error {
            status: Some(503),
            ..Error::new("HTTP 503: busy")
        };
        let (calls, error, elapsed) = attempts(failure.clone()).await;
        assert_eq!((calls, error), (5, failure));
        assert!((15..30).contains(&elapsed.as_secs()), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn client_and_connection_errors_fail_immediately() {
        for status in NO_RETRY {
            let failure = Error {
                status: Some(status),
                ..Error::new("no")
            };
            assert_eq!(attempts(failure).await.0, 1);
        }
        let (calls, error, _) = attempts(Error::type_error("fetch failed")).await;
        assert_eq!((calls, error.name), (1, "ConnectionError"));
        assert!(error.message.ends_with("Original error: fetch failed"));
    }
}
