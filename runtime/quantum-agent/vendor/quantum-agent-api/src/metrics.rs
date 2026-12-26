//! The `lg_api_*` metrics (upstream's `self-hosted-agent-server-metrics`). Two sets:
//!
//! - the Agent Server UI metrics (`lsd_web_metric=true` upstream): the Prometheus `/metrics`
//!   scrape carries them by default;
//! - internal metrics (run lifecycle, streaming): shown only with
//!   `EXPOSE_INTERNAL_METRICS_PROMETHEUS=true` (upstream sends them to Datadog instead) and
//!   recorded up to `METRIC_MAX_EMITTING_TIER` (CRITICAL 1, INFO 2, DEBUG 3, DEEP_DEBUG 4;
//!   the default is 2).
//!
//! Names carry the `METRIC_PREFIX` prefix (default `lg_api_`). Counters and gauges are plain
//! atomics (no registry): the metrics handler reads and renders them, so no dependency on a
//! metrics crate. Histograms keep the recent observations in a fixed ring and report fixed
//! buckets (the Prometheus exposition the OTel exporter gives is quantile-less histograms too).

use std::sync::atomic::{AtomicU64, Ordering};

/// `METRIC_PREFIX` (default `lg_api_`): the metrics' name prefix.
pub fn prefix() -> String {
    std::env::var("METRIC_PREFIX").unwrap_or_else(|_| "lg_api_".into())
}

/// `EXPOSE_INTERNAL_METRICS_PROMETHEUS` (upstream `langgraph_api.config`, default false):
/// internal metrics join the Prometheus `/metrics` scrape when set.
pub fn expose_internal() -> bool {
    matches!(
        std::env::var("EXPOSE_INTERNAL_METRICS_PROMETHEUS").ok().as_deref().map(str::trim),
        Some(s) if s.eq_ignore_ascii_case("true") || s == "1" || s.eq_ignore_ascii_case("yes")
    )
}

/// `METRIC_MAX_EMITTING_TIER` (default 2, INFO): internal metrics at or below this tier are
/// recorded; higher ones stay zero.
pub fn max_tier() -> u8 {
    std::env::var("METRIC_MAX_EMITTING_TIER").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2)
}

/// Whether an internal metric of `tier` is recorded at all (`EXPOSE_INTERNAL_METRICS_PROMETHEUS`
/// false skips them entirely: upstream exports them to Datadog instead, which is not implemented).
pub fn records(tier: u8) -> bool {
    expose_internal() && tier <= max_tier()
}

// ------------------------------------------------------------------------------ counters

pub struct Counter {
    pub tier: u8,
    pub name: &'static str,
    pub help: &'static str,
    pub v: AtomicU64,
}

impl Counter {
    pub fn add(&self, n: u64) {
        if records(self.tier) {
            self.v.fetch_add(n, Ordering::Relaxed);
        }
    }
    /// Counters are UI metrics by default: they always record (their `tier` only decides
    /// whether they count as internal).
    pub fn add_ui(&self, n: u64) {
        self.v.fetch_add(n, Ordering::Relaxed);
    }
}

// ----------------------------------------------------------------------------- histograms

/// A histogram with fixed millisecond buckets, backed by a lock-free ring of the most recent
/// observations. No metrics crate: the exposition is built on scrape from the ring, so an
/// observation is one atomic store and a scrape is a bounded scan.
pub struct Histogram {
    pub tier: u8,
    pub name: &'static str,
    pub help: &'static str,
    /// Bucket upper bounds in seconds (the Prometheus exposition's `+Inf` is one more).
    pub buckets: &'static [f64],
    /// Bucket numbers (0..=buckets.len(), `buckets.len()` = `+Inf`) of the ring's slots: an
    /// observation writes its bucket into the next slot, so a scrape sees the most recent
    /// [`HISTOGRAM_RING`] observations. `u64::MAX` marks an unused slot.
    ring: [AtomicU64; HISTOGRAM_RING],
    /// Cumulative sum in milliseconds (the `_sum`, not bounded by the ring).
    total: AtomicU64,
    next: AtomicU64,
}

const HISTOGRAM_BUCKETS: usize = 13;
const HISTOGRAM_RING: usize = 8192;

impl Histogram {
    const fn new(tier: u8, name: &'static str, help: &'static str, buckets: &'static [f64]) -> Self {
        Histogram {
            tier,
            name,
            help,
            buckets,
            // a repeat expression of a const call — const-initializable for the statics
            ring: [const { AtomicU64::new(u64::MAX) }; HISTOGRAM_RING],
            total: AtomicU64::new(0),
            next: AtomicU64::new(0),
        }
    }
    /// Observe a duration in seconds.
    pub fn observe(&self, secs: f64) {
        self.total.fetch_add((secs * 1000.0) as u64, Ordering::Relaxed);
        let slot = self.next.fetch_add(1, Ordering::Relaxed) % HISTOGRAM_RING as u64;
        self.ring[slot as usize].store(bucket_of(self.buckets, secs) as u64, Ordering::Relaxed);
    }
    /// How many observations the ring holds.
    pub fn count(&self) -> u64 {
        self.next.load(Ordering::Relaxed).min(HISTOGRAM_RING as u64)
    }
    /// The exposition: cumulative counts per bucket and the `+Inf` one (of the ring's most
    /// recent observations), plus `_sum`/`_count`.
    pub fn render(&self, p: &str, out: &mut String) {
        let mut cum = [0u64; HISTOGRAM_BUCKETS + 1];
        let mut sum = 0u64;
        let held = self.count();
        for c in &self.ring[..held as usize] {
            let b = c.load(Ordering::Relaxed);
            if b != u64::MAX {
                cum[b as usize] += 1;
                sum += 1;
            }
        }
        out.push_str(&format!("# HELP {p}{} {help}\n# TYPE {p}{} histogram\n", self.name, self.name, help = self.help));
        let mut below = 0u64;
        for (i, b) in self.buckets.iter().enumerate() {
            below += cum[i];
            out.push_str(&format!("{p}{}_bucket{{le=\"{b:.1}\"}} {below}\n", self.name));
        }
        out.push_str(&format!("{p}{}_bucket{{le=\"+Inf\"}} {}\n", self.name, sum));
        out.push_str(&format!("{p}{}_sum {}\n", self.name, self.total.load(Ordering::Relaxed)));
        out.push_str(&format!("{p}{}_count {}\n", self.name, sum));
    }
    /// The mean over all observations (JSON): the cumulative `_sum` over the cumulative count.
    pub fn mean_ms(&self) -> Option<f64> {
        let n = self.next.load(Ordering::Relaxed);
        (n > 0).then(|| self.total.load(Ordering::Relaxed) as f64 / n as f64)
    }
}

fn bucket_of(buckets: &[f64], secs: f64) -> u8 {
    let ms = secs * 1000.0;
    buckets.iter().filter(|&&b| ms > b).count().min(HISTOGRAM_BUCKETS) as u8
}

// ----------------------------------------------------------------------- the UI metric set

pub static HTTP_REQUESTS_TOTAL: Counter = Counter { tier: 2, name: "http_requests_total", help: "Total HTTP requests to the server.", v: AtomicU64::new(0) };
pub static HTTP_REQUESTS_LATENCY: Histogram = Histogram::new(
    2,
    "http_requests_latency",
    "HTTP request latency in milliseconds.",
    &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0, 30000.0],
);
pub static RUN_QUEUE_WAIT_1ST: Histogram = Histogram::new(
    2,
    "run_queue_wait_time_1st_attempt",
    "Time runs spend waiting in the queue before their first attempt, in milliseconds.",
    &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0, 30000.0],
);

// the Postgres pool's queued-request and error counters (upstream's
// `lg_api_pg_pool_requests_queued_total` / `_errors_total`): queued counts gets that waited
// (no connection free), errors the waits that timed out or failed
pub static PG_POOL_REQUESTS_QUEUED_TOTAL: Counter = Counter { tier: 1, name: "pg_pool_requests_queued_total", help: "Postgres connection requests that waited for a free connection.", v: AtomicU64::new(0) };
pub static PG_POOL_REQUESTS_ERRORS_TOTAL: Counter = Counter { tier: 1, name: "pg_pool_requests_errors_total", help: "Postgres connection request errors (timeouts, pool closed).", v: AtomicU64::new(0) };

// ------------------------------------------------------------------ internal (run lifecycle)

pub static RUN_ATTEMPT_STARTED: Counter = Counter { tier: 1, name: "run_attempt_started_counter", help: "Run execution attempts started.", v: AtomicU64::new(0) };
pub static RUN_SUCCESS: Counter = Counter { tier: 1, name: "run_success_counter", help: "Runs completed successfully.", v: AtomicU64::new(0) };
pub static RUN_CANCELED_BY_REQUEST: Counter = Counter { tier: 1, name: "run_canceled_by_request_counter", help: "Runs canceled by an explicit cancel request.", v: AtomicU64::new(0) };
pub static RUN_FAILED_RETRIABLE: Counter = Counter { tier: 1, name: "run_failed_retriable_counter", help: "Run attempts failed with a retriable error (requeued).", v: AtomicU64::new(0) };
pub static RUN_FAILED_AFTER_RETRY: Counter = Counter { tier: 1, name: "run_failed_after_retry_counter", help: "Runs that failed after exhausting the retry limit.", v: AtomicU64::new(0) };
pub static RUN_EXCEED_MAX_ATTEMPTS_AT_START: Counter = Counter { tier: 1, name: "run_exceed_max_attempts_at_start_counter", help: "Runs rejected at start because max attempts were already exceeded.", v: AtomicU64::new(0) };
pub static RUN_ABANDONED_BY_SHUTDOWN: Counter = Counter { tier: 1, name: "run_abandoned_by_shutdown_counter", help: "Runs abandoned during server shutdown (drained).", v: AtomicU64::new(0) };
pub static RUN_SET_STATUS_ERROR: Counter = Counter { tier: 1, name: "run_set_status_error_counter", help: "Errors while updating a run's status.", v: AtomicU64::new(0) };
pub static FAILED_TO_FETCH_RUNS: Counter = Counter { tier: 1, name: "failed_to_fetch_runs_counter", help: "Failures fetching runs from the queue.", v: AtomicU64::new(0) };
pub static RUN_EXECUTION_LATENCY: Histogram = Histogram::new(
    2,
    "run_execution_latency",
    "End-to-end run execution latency in milliseconds.",
    &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0, 30000.0],
);
pub static RUN_QUEUE_WAIT_RETRY: Histogram = Histogram::new(
    2,
    "run_queue_wait_time_retry_attempt",
    "Queue wait time on retry attempts (after the first), in milliseconds.",
    &[1.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0, 30000.0],
);
pub static STREAM_PUBLISH_LATENCY: Histogram = Histogram::new(
    2,
    "stream_publish_latency",
    "Latency of publishing stream chunks to the shared log, in milliseconds.",
    &[0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 5000.0],
);
pub static SERVER_STARTED: Counter = Counter { tier: 2, name: "server_started_counter", help: "Server start events.", v: AtomicU64::new(0) };
pub static SERVER_REQUESTED_TO_STOP: Counter = Counter { tier: 2, name: "server_requested_to_stop_counter", help: "Graceful shutdown requests received.", v: AtomicU64::new(0) };

// ------------------------------------------------------------------------------ rendering

/// The Prometheus text of the counters and histograms (the gauges are rendered by the handler,
/// which knows the pool and worker values). Internal ones only when exposed.
pub fn counters_prometheus(p: &str) -> String {
    let mut s = String::new();
    let mut counter = |c: &Counter, internal: bool| {
        if internal && !records(c.tier) {
            return;
        }
        s.push_str(&format!("# HELP {p}{} {help}\n# TYPE {p}{} counter\n", c.name, c.name, help = c.help));
        s.push_str(&format!("{p}{} {}\n", c.name, c.v.load(Ordering::Relaxed)));
    };
    // UI metrics (always)
    counter(&HTTP_REQUESTS_TOTAL, false);
    // internal ones (only when exposed, at or below the tier)
    counter(&PG_POOL_REQUESTS_QUEUED_TOTAL, true);
    counter(&PG_POOL_REQUESTS_ERRORS_TOTAL, true);
    counter(&RUN_ATTEMPT_STARTED, true);
    counter(&RUN_SUCCESS, true);
    counter(&RUN_CANCELED_BY_REQUEST, true);
    counter(&RUN_FAILED_RETRIABLE, true);
    counter(&RUN_FAILED_AFTER_RETRY, true);
    counter(&RUN_EXCEED_MAX_ATTEMPTS_AT_START, true);
    counter(&RUN_ABANDONED_BY_SHUTDOWN, true);
    counter(&RUN_SET_STATUS_ERROR, true);
    counter(&FAILED_TO_FETCH_RUNS, true);
    counter(&SERVER_STARTED, true);
    counter(&SERVER_REQUESTED_TO_STOP, true);
    // the UI histograms always render (upstream: UI metrics ignore the emit settings);
    // the internal ones only when exposed, at or below the tier
    HTTP_REQUESTS_LATENCY.render(p, &mut s);
    RUN_QUEUE_WAIT_1ST.render(p, &mut s);
    for h in [&RUN_EXECUTION_LATENCY, &RUN_QUEUE_WAIT_RETRY, &STREAM_PUBLISH_LATENCY] {
        if records(h.tier) {
            h.render(p, &mut s);
        }
    }
    s
}

/// The JSON form (`/metrics?format=json`) carries the means of the histograms alongside the
/// queue and worker gauges (the reference's JSON has queue and workers only; the extra
/// histogram means do not change its shape).
pub fn histograms_json(p: &str) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::json;
    let mut m = serde_json::Map::new();
    let hist = |h: &Histogram| {
        h.mean_ms().map(|ms| json!({"mean_ms": ms, "count": h.count()}))
    };
    m.insert(format!("{p}http_requests_latency"), hist(&HTTP_REQUESTS_LATENCY).unwrap_or(serde_json::Value::Null));
    m.insert(format!("{p}run_queue_wait_time_1st_attempt"), hist(&RUN_QUEUE_WAIT_1ST).unwrap_or(serde_json::Value::Null));
    m
}
