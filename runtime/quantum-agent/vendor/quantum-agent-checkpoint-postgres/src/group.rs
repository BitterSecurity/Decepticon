//! Group commit for the Postgres checkpointer's saves (`put`, `put_writes`), as upstream's
//! checkpointer does (the server's Go core with `PREFER_GRPC_CHECKPOINTER=true`, and
//! `langgraph_runtime_postgres.checkpoint`'s ingestion loop): saves that arrive within a short
//! window go to the database together, one transaction for the lot, and every caller returns once
//! that transaction committed.
//!
//! - `CHECKPOINT_BATCH_DELAY` (default 5 ms, upstream's Go default): how long the first save of a
//!   batch waits for others. Float seconds as upstream (`0.005`), or a Go duration (`5ms`).
//! - `CHECKPOINT_MAX_BATCH_SIZE` (default 1000): a batch closes at this many saves; `1` (or `0`)
//!   turns batching off (each save its own statement, as before).
//! - `CHECKPOINT_BATCH_CONCURRENCY` (default 4; not upstream's): how many batches commit at once.
//!   Saves that arrive while every slot is taken wait together in the open batch.
//!
//! When a batch's first save waits ([`Window`]): the server's checkpointer always waits, as
//! upstream's ingestion loop does, so the saves a lone run makes within one window commit in one
//! transaction, typically a step's tasks' writes with the checkpoint that follows them (upstream's
//! per-run transactions). The library's saver (`PgSaver::connect`; upstream's library
//! `PostgresSaver` does not batch) waits only while a save of another thread is in flight, so a
//! lone run's saves commit at once.
//!
//! One deviation: upstream commits one batch at a time (one ingestion loop). With one slot the
//! batches queued behind each other's commits (10 s smoke windows: 160 run/s against 215 before
//! batching, Postgres at a third of its earlier load — the commit pipeline, not the database, was
//! the limit). With 4, interleaved 30 s windows, two rounds: 171 / 180 run/s at 60 / 85 users
//! against 178 / 167 before (noise on the shared host ±10 %), the same transactions per run as one
//! slot (w1: 16.4). Each caller awaits its own commit before it makes a save that depends on it
//! (the engine chains a thread's checkpoints), so batches committing side by side do not reorder
//! a thread's dependent saves.
//!
//! A batch that fails with a connection error fails every member with that error (upstream fails
//! the whole batch; the callers' retry of transient errors applies); any other failure is retried
//! member by member, so that each caller gets its own result and one bad save does not fail the
//! others.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quantum_agent_checkpoint::value::Error;

/// Upstream's Go defaults (`core/config/config.go`, quoted in `langgraph_api/config`).
pub const DEFAULT_DELAY: Duration = Duration::from_millis(5);
pub const DEFAULT_MAX: usize = 1000;

/// A Go-style duration (`5ms`, `1.5s`, `250us`) or float seconds (`0.005`).
pub fn parse_delay(s: &str) -> Option<Duration> {
    let s = s.trim();
    if let Ok(secs) = s.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs));
    }
    let units: [(&str, f64); 6] = [("ns", 1e-9), ("us", 1e-6), ("µs", 1e-6), ("ms", 1e-3), ("s", 1.0), ("m", 60.0)];
    for (u, mul) in units {
        if let Some(n) = s.strip_suffix(u)
            && let Ok(v) = n.trim().parse::<f64>()
            && v.is_finite()
            && v >= 0.0
        {
            return Some(Duration::from_secs_f64(v * mul));
        }
    }
    None
}

/// Batches committing at once by default ([`from_env`]).
pub const DEFAULT_SLOTS: usize = 4;

/// `(CHECKPOINT_BATCH_DELAY, CHECKPOINT_MAX_BATCH_SIZE, CHECKPOINT_BATCH_CONCURRENCY)` from the
/// environment, the defaults when unset or unparsable.
pub fn from_env() -> (Duration, usize, usize) {
    let delay = std::env::var("CHECKPOINT_BATCH_DELAY").ok().and_then(|s| parse_delay(&s)).unwrap_or(DEFAULT_DELAY);
    let max = std::env::var("CHECKPOINT_MAX_BATCH_SIZE").ok().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(DEFAULT_MAX);
    let slots = std::env::var("CHECKPOINT_BATCH_CONCURRENCY").ok().and_then(|s| s.trim().parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(DEFAULT_SLOTS);
    (delay, max, slots)
}

type Reply = tokio::sync::oneshot::Sender<Result<(), Error>>;

/// When a batch's first save waits the window for others.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Window {
    /// Upstream's server checkpointer: the Go core's ingestion loop takes a batch's first save,
    /// then whatever else arrives within the window.
    Always,
    /// Only while a save of another thread is in flight (waiting or committing).
    Shared,
}

struct Batch<T> {
    items: Mutex<Vec<(Arc<T>, Reply)>>,
    full: tokio::sync::Notify,
}

/// Saves of type `T` grouped into batches.
pub(crate) struct Group<T> {
    open: Mutex<Option<Arc<Batch<T>>>>,
    /// One permit per batch committing: at most this many at once; saves arriving while every
    /// one is taken wait together in the open batch.
    commit: tokio::sync::Semaphore,
    pub(crate) delay: Duration,
    pub(crate) max: usize,
    pub(crate) window: Window,
    /// Saves submitted and not yet answered, by key (a hash of the thread).
    active: Mutex<std::collections::HashMap<u64, usize>>,
    /// Batches committed (for tests and stats).
    batches: std::sync::atomic::AtomicU64,
}

/// A save counted in [`Group::active`] until dropped.
struct Active<'a>(&'a Mutex<std::collections::HashMap<u64, usize>>, u64);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

/// The first caller of a batch, which commits it. Dropped before it took the batch (its caller
/// gone), it closes the batch and drops the others' replies: they then save on their own.
struct Lead<'a, T> {
    open: &'a Mutex<Option<Arc<Batch<T>>>>,
    b: Arc<Batch<T>>,
    taken: bool,
}

impl<T> Lead<'_, T> {
    fn take(&mut self) -> Vec<(Arc<T>, Reply)> {
        self.close();
        self.taken = true;
        std::mem::take(&mut *self.b.items.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn close(&self) {
        let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
        if open.as_ref().is_some_and(|o| Arc::ptr_eq(o, &self.b)) {
            *open = None;
        }
    }
}

impl<T> Drop for Lead<'_, T> {
    fn drop(&mut self) {
        if !self.taken {
            self.close();
            self.b.items.lock().unwrap_or_else(|p| p.into_inner()).clear();
        }
    }
}

impl<T> Group<T> {
    pub(crate) fn new(delay: Duration, max: usize, slots: usize, window: Window) -> Self {
        Group { open: Mutex::new(None), commit: tokio::sync::Semaphore::new(slots.max(1)), delay, max, window, active: Default::default(), batches: Default::default() }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.max > 1
    }

    /// Batches committed so far.
    #[cfg(test)]
    pub(crate) fn batches(&self) -> u64 {
        self.batches.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Save `op` (of thread `key`) in a batch and return once the batch committed. `run` commits
    /// a batch (its results in the order of the saves); `one` saves `op` alone (batching off, or
    /// the batch's first caller went away before committing it).
    pub(crate) fn submit<R, RF, O, OF>(&self, key: u64, op: T, run: R, one: O) -> impl Future<Output = Result<(), Error>>
    where
        R: FnOnce(Vec<Arc<T>>) -> RF,
        RF: Future<Output = Vec<Result<(), Error>>>,
        O: FnOnce(Arc<T>) -> OF,
        OF: Future<Output = Result<(), Error>>,
    {
        // shared before the future is built: a waiting save holds a pointer to its op
        self.submit_shared(key, Arc::new(op), run, one)
    }

    async fn submit_shared<R, RF, O, OF>(&self, key: u64, op: Arc<T>, run: R, one: O) -> Result<(), Error>
    where
        R: FnOnce(Vec<Arc<T>>) -> RF,
        RF: Future<Output = Vec<Result<(), Error>>>,
        O: FnOnce(Arc<T>) -> OF,
        OF: Future<Output = Result<(), Error>>,
    {
        if !self.enabled() {
            return Box::pin(one(op)).await;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let others = {
            let mut m = self.active.lock().unwrap_or_else(|p| p.into_inner());
            *m.entry(key).or_default() += 1;
            m.len() > 1
        };
        let _active = Active(&self.active, key);
        let lead = {
            let mut open = self.open.lock().unwrap_or_else(|p| p.into_inner());
            match open.clone() {
                Some(b) => {
                    let n = {
                        let mut items = b.items.lock().unwrap_or_else(|p| p.into_inner());
                        items.push((op.clone(), tx));
                        items.len()
                    };
                    if n >= self.max {
                        *open = None;
                        b.full.notify_one();
                    }
                    None
                }
                None => {
                    let b = Arc::new(Batch { items: Mutex::new(vec![(op.clone(), tx)]), full: tokio::sync::Notify::new() });
                    *open = Some(b.clone());
                    Some(b)
                }
            }
        };
        // the leader's waits and commit on the heap: a save waiting for its batch holds its op
        // pointer and its reply, not the leader's state
        if let Some(b) = lead {
            Box::pin(self.lead(b, others, run)).await;
        }
        match rx.await {
            Ok(r) => r,
            Err(_) => {
                Box::pin(async {
                    let _commit = self.commit.acquire().await;
                    one(op).await
                })
                .await
            }
        }
    }

    /// Commit batch `b` as its first caller and send each of its saves its result.
    async fn lead<R, RF>(&self, b: Arc<Batch<T>>, others: bool, run: R)
    where
        R: FnOnce(Vec<Arc<T>>) -> RF,
        RF: Future<Output = Vec<Result<(), Error>>>,
    {
        let mut lead = Lead { open: &self.open, b: b.clone(), taken: false };
        if !self.delay.is_zero() && (self.window == Window::Always || others) {
            let _ = tokio::time::timeout(self.delay, b.full.notified()).await;
        }
        // saves that arrive while every commit slot is taken join this one
        let _commit = self.commit.acquire().await;
        let items = lead.take();
        let ops: Vec<Arc<T>> = items.iter().map(|i| i.0.clone()).collect();
        let results = run(ops).await;
        self.batches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for ((_, reply), r) in items.into_iter().zip(results) {
            let _ = reply.send(r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_checkpoint::value::fail;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn delays_parse_as_upstream_writes_them() {
        assert_eq!(parse_delay("0.005"), Some(Duration::from_millis(5)));
        assert_eq!(parse_delay("5ms"), Some(Duration::from_millis(5)));
        assert_eq!(parse_delay("0"), Some(Duration::ZERO));
        assert_eq!(parse_delay("1s"), Some(Duration::from_secs(1)));
        assert_eq!(parse_delay("250us"), Some(Duration::from_micros(250)));
        assert_eq!(parse_delay("-1"), None);
        assert_eq!(parse_delay("soon"), None);
    }

    /// Concurrent saves form one batch in submission order; past the maximum a second batch.
    #[tokio::test]
    async fn concurrent_saves_share_a_batch_in_order_up_to_the_maximum() {
        let g: Group<usize> = Group::new(Duration::from_millis(50), 4, 1, Window::Shared);
        let batches: Mutex<Vec<Vec<usize>>> = Mutex::new(Vec::new());
        let singles = AtomicUsize::new(0);
        // a save of another thread in flight
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
        let busy = g.submit(
            99,
            99,
            |ops| async move {
                let _ = hold_rx.await;
                ops.iter().map(|_| Ok(())).collect()
            },
            |_| async { Ok(()) },
        );
        let futs = (0..6).map(|i| {
            g.submit(
                i as u64,
                i,
                |ops| {
                    batches.lock().unwrap().push(ops.iter().map(|o| **o).collect());
                    async move { ops.iter().map(|_| Ok(())).collect() }
                },
                |_| {
                    singles.fetch_add(1, Ordering::Relaxed);
                    async { Ok(()) }
                },
            )
        });
        let all = async {
            let r = futures::future::join_all(futs).await;
            r
        };
        let release = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = hold_tx.send(());
        };
        let (b, r, _) = tokio::join!(busy, all, release);
        b.unwrap();
        for r in r {
            r.unwrap();
        }
        assert_eq!(*batches.lock().unwrap(), vec![vec![0, 1, 2, 3], vec![4, 5]]);
        assert_eq!(singles.load(Ordering::Relaxed), 0);
        assert_eq!(g.batches(), 3);
    }

    /// `Always` holds a lone thread's first save for the 50 ms window and its save made at 20 ms
    /// commits with it; `Shared` commits each at once.
    #[tokio::test(start_paused = true)]
    async fn the_window_decides_whether_a_lone_threads_save_waits() {
        let ms = Duration::from_millis;
        for (window, want) in [(Window::Always, vec![(vec![0, 1], ms(50))]), (Window::Shared, vec![(vec![0], ms(0)), (vec![1], ms(20))])] {
            let g: Group<usize> = Group::new(ms(50), 100, 1, window);
            let batches: Mutex<Vec<(Vec<usize>, Duration)>> = Mutex::new(Vec::new());
            let t0 = tokio::time::Instant::now();
            let save = |i: usize| {
                g.submit(
                    1,
                    i,
                    |ops| {
                        batches.lock().unwrap().push((ops.iter().map(|o| **o).collect(), t0.elapsed()));
                        async move { ops.iter().map(|_| Ok(())).collect() }
                    },
                    |_| async { Ok(()) },
                )
            };
            let next = async {
                tokio::time::sleep(ms(20)).await;
                save(1).await
            };
            let (a, b) = tokio::join!(save(0), next);
            a.unwrap();
            b.unwrap();
            assert_eq!(*batches.lock().unwrap(), want, "{window:?}");
        }
    }

    /// Each caller gets its own result.
    #[tokio::test]
    async fn every_caller_gets_its_own_result() {
        let g: Group<usize> = Group::new(Duration::from_millis(20), 100, 1, Window::Shared);
        let futs = (0..5).map(|i| {
            g.submit(
                i as u64,
                i,
                |ops| async move { ops.iter().map(|o| if **o == 2 { Err(fail("CheckpointSaverError", "bad")) } else { Ok(()) }).collect() },
                |_| async { Ok(()) },
            )
        });
        let r: Vec<bool> = futures::future::join_all(futs).await.iter().map(|r| r.is_ok()).collect();
        assert_eq!(r, vec![true, true, false, true, true]);
    }

    /// The first caller gone before committing: the others save on their own.
    #[tokio::test]
    async fn a_leader_dropped_before_commit_leaves_the_others_to_save_alone() {
        let g: Arc<Group<usize>> = Arc::new(Group::new(Duration::from_millis(200), 100, 1, Window::Shared));
        let singles = Arc::new(AtomicUsize::new(0));
        // a save in flight (committing for a while), so that the next first save waits
        let busy = {
            let g = g.clone();
            tokio::spawn(async move {
                g.submit(
                    9,
                    9,
                    |ops| async move {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        ops.iter().map(|_| Ok(())).collect()
                    },
                    |_| async { Ok(()) },
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let lead = {
            let g = g.clone();
            tokio::spawn(async move { g.submit(0, 0, |ops| async move { ops.iter().map(|_| Ok(())).collect() }, |_| async { Ok(()) }).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let other = {
            let (g, s) = (g.clone(), singles.clone());
            tokio::spawn(async move {
                g.submit(
                    1,
                    1,
                    |_| async { panic!("not the leader") },
                    move |_| {
                        s.fetch_add(1, Ordering::Relaxed);
                        async { Ok(()) }
                    },
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        lead.abort();
        other.await.unwrap().unwrap();
        busy.await.unwrap().unwrap();
        assert_eq!(singles.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn batching_off_saves_each_alone() {
        let g: Group<usize> = Group::new(DEFAULT_DELAY, 1, 1, Window::Always);
        let n = AtomicUsize::new(0);
        g.submit(7, 7, |_| async { panic!("no batches") }, |_| {
            n.fetch_add(1, Ordering::Relaxed);
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(n.load(Ordering::Relaxed), 1);
    }
}
