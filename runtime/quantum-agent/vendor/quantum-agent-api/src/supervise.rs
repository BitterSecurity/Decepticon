//! Supervision of the server's background loops (cron scheduler, thread TTL sweeper, cluster
//! lease/takeover loop): a loop that panics is logged and started again with backoff, and each
//! loop reports a heartbeat after every iteration. `/ok?check_db=1` fails while a loop is dead
//! (restarting) or has not completed an iteration for too long — the reference's health check
//! fails when its workers or database are unhealthy.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

#[derive(Debug)]
struct LoopState {
    /// Expected time between heartbeats.
    period: Duration,
    last_beat: Instant,
    /// Not running (between a panic and its restart).
    dead: bool,
    restarts: u64,
    /// The last iteration failed (e.g. the database was unreachable).
    last_error: Option<String>,
    consecutive_errors: u64,
}

/// Heartbeats of the background loops.
#[derive(Debug, Default)]
pub struct Loops {
    loops: Mutex<BTreeMap<&'static str, LoopState>>,
}

/// A loop is stale once it missed this many periods (and at least [`MIN_STALE`]).
const STALE_PERIODS: u32 = 3;
const MIN_STALE: Duration = Duration::from_secs(60);
/// Failed iterations in a row before the loop counts as unhealthy.
const UNHEALTHY_ERRORS: u64 = 3;

impl Loops {
    fn register(&self, name: &'static str, period: Duration) {
        self.loops.lock().unwrap().insert(
            name,
            LoopState { period, last_beat: Instant::now(), dead: false, restarts: 0, last_error: None, consecutive_errors: 0 },
        );
    }

    fn with(&self, name: &'static str, f: impl FnOnce(&mut LoopState)) {
        if let Some(s) = self.loops.lock().unwrap().get_mut(name) {
            f(s);
        }
    }

    /// An iteration of `name` completed.
    pub fn beat(&self, name: &'static str) {
        self.with(name, |s| {
            s.last_beat = Instant::now();
            s.last_error = None;
            s.consecutive_errors = 0;
        });
    }

    /// An iteration of `name` ended with an error (the loop goes on).
    pub fn failed(&self, name: &'static str, error: impl std::fmt::Display) {
        let error = error.to_string();
        tracing::warn!(loop_name = name, error = %error, "background loop iteration failed");
        self.with(name, |s| {
            // still alive: the heartbeat moves, the error is recorded
            s.last_beat = Instant::now();
            s.consecutive_errors += 1;
            s.last_error = Some(error);
        });
    }

    /// The problems of unhealthy loops (empty when all are healthy).
    pub fn problems(&self) -> Vec<String> {
        let now = Instant::now();
        let g = self.loops.lock().unwrap();
        let mut out = Vec::new();
        for (name, s) in g.iter() {
            let stale = (s.period * STALE_PERIODS).max(MIN_STALE);
            if s.dead {
                out.push(format!("{name}: not running (restart {})", s.restarts));
            } else if now.duration_since(s.last_beat) > stale {
                out.push(format!("{name}: no progress for {:.0} s", now.duration_since(s.last_beat).as_secs_f64()));
            } else if s.consecutive_errors >= UNHEALTHY_ERRORS {
                out.push(format!("{name}: {} failed iterations: {}", s.consecutive_errors, s.last_error.as_deref().unwrap_or_default()));
            }
        }
        out
    }

    /// The loops' state as JSON (`/ok?check_db=1` details).
    pub fn snapshot(&self) -> Value {
        let now = Instant::now();
        let g = self.loops.lock().unwrap();
        Value::Object(
            g.iter()
                .map(|(name, s)| {
                    (
                        name.to_string(),
                        json!({
                            "running": !s.dead,
                            "since_beat_s": (now.duration_since(s.last_beat).as_secs_f64() * 10.0).round() / 10.0,
                            "restarts": s.restarts,
                            "consecutive_errors": s.consecutive_errors,
                        }),
                    )
                })
                .collect(),
        )
    }
}

/// Run `make()` on a task as the loop `name` (heartbeat about every `period`), starting it
/// again with backoff (1 s doubling to 30 s) whenever it panics, until it returns normally
/// (its stop signal).
pub fn spawn_supervised<F, Fut>(loops: std::sync::Arc<Loops>, name: &'static str, period: Duration, make: F) -> tokio::task::JoinHandle<()>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    loops.register(name, period);
    tokio::spawn(async move {
        let mut delay = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            match tokio::spawn(make()).await {
                Ok(()) => return,
                Err(e) if e.is_cancelled() => return,
                Err(e) => {
                    let msg = panic_message(e.into_panic());
                    loops.with(name, |s| {
                        s.dead = true;
                        s.restarts += 1;
                        s.last_error = Some(msg.clone());
                    });
                    // a loop that ran a while before panicking starts over with a short delay
                    if started.elapsed() > Duration::from_secs(60) {
                        delay = Duration::from_secs(1);
                    }
                    tracing::error!(loop_name = name, panic = %msg, restart_in_s = delay.as_secs_f64(), "background loop panicked; restarting");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(30));
                    loops.with(name, |s| {
                        s.dead = false;
                        s.last_beat = Instant::now();
                    });
                }
            }
        }
    })
}

/// The text of a panic payload.
pub fn panic_message(p: Box<dyn std::any::Any + Send>) -> String {
    match p.downcast::<String>() {
        Ok(s) => *s,
        Err(p) => p.downcast_ref::<&str>().map(|s| s.to_string()).unwrap_or_else(|| "panic".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test(start_paused = true)]
    async fn a_panicking_loop_restarts_and_reports() {
        let loops = Arc::new(Loops::default());
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let h = spawn_supervised(loops.clone(), "t", Duration::from_secs(1), move || {
            let n = n2.clone();
            async move {
                if n.fetch_add(1, Ordering::SeqCst) < 2 {
                    panic!("boom");
                }
            }
        });
        h.await.unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 3);
        assert!(loops.problems().is_empty());
        assert_eq!(loops.snapshot()["t"]["restarts"], json!(2));
    }

    #[tokio::test(start_paused = true)]
    async fn stale_and_failing_loops_are_unhealthy() {
        let loops = Loops::default();
        loops.register("a", Duration::from_secs(1));
        loops.register("b", Duration::from_secs(1));
        tokio::time::advance(Duration::from_secs(61)).await;
        for _ in 0..3 {
            loops.failed("b", "db down");
        }
        let p = loops.problems();
        assert!(p.iter().any(|s| s.starts_with("a: no progress")), "{p:?}");
        assert!(p.iter().any(|s| s.starts_with("b: 3 failed iterations")), "{p:?}");
        loops.beat("a");
        loops.beat("b");
        assert!(loops.problems().is_empty());
    }
}
