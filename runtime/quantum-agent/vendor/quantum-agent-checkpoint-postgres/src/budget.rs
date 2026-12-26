//! One Postgres connection budget for a process: upstream's server keeps the checkpointer, the
//! store and its own records on one pool (`langgraph_runtime_postgres.database`, at most
//! `LANGGRAPH_POSTGRES_POOL_MAX_SIZE` connections). Here the checkpointer borrows the records
//! pool's connections ([`crate::PgSaver::on_pool`]), and the store keeps its own
//! ([`crate::PostgresStore`]); a shared [`ConnBudget`] keeps the two pools'
//! connections together at most its size.
//!
//! A connection counts from before it is dialed until its driver task ends (the socket closed):
//! the [`Permit`] lives in that task. A component that needs a connection while the budget is
//! spent asks the others to close an idle one ([`Reclaim`]); one that waits for a permit
//! ([`ConnBudget::take`]) keeps asking while it waits, so an idle connection anywhere is not
//! kept from a component that needs it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// A component that can close one of its idle connections on request.
pub trait Reclaim: Send + Sync {
    /// Close one connection no call has used for at least `idle` (keeping the component's last
    /// one). `true` if one was closed (its permit returns when its driver task ends).
    fn reclaim_idle(&self, idle: Duration) -> bool;
}

/// At most `max` connections open at once among the components that share it.
pub struct ConnBudget {
    max: usize,
    open: AtomicUsize,
    freed: tokio::sync::Notify,
    members: Mutex<Vec<(usize, Weak<dyn Reclaim>)>>,
    ids: AtomicUsize,
}

impl std::fmt::Debug for ConnBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnBudget").field("max", &self.max).field("open", &self.open()).finish()
    }
}

/// One counted connection; returned to the budget when dropped.
pub struct Permit(Arc<ConnBudget>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::AcqRel);
        self.0.freed.notify_one();
    }
}

/// How long a connection stays idle before a component that would only *like* another one
/// (it can share a busy one meanwhile: [`crate::PostgresStore`]) has it closed: under steady load
/// the components do not trade connections back and forth, after a burst one's idle connections
/// pass to another. A waiter that needs a connection ([`ConnBudget::take`]) takes any idle one.
pub const RECLAIM_IDLE: Duration = Duration::from_secs(1);

/// While a waiter has no permit it asks the others to give up an idle connection this often
/// (a connection that went idle after the last request is found by the next).
const ASK_EVERY: Duration = Duration::from_millis(100);

impl ConnBudget {
    pub fn new(max: usize) -> Arc<Self> {
        Arc::new(ConnBudget { max: max.max(1), open: AtomicUsize::new(0), freed: tokio::sync::Notify::new(), members: Mutex::new(Vec::new()), ids: AtomicUsize::new(1) })
    }

    /// The most connections open at once.
    pub fn max(&self) -> usize {
        self.max
    }

    /// Connections counted now (open, or being dialed).
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }

    /// An id for a component's requests ([`ConnBudget::take`], [`ConnBudget::reclaim`] skip the
    /// asker itself).
    pub fn id(&self) -> usize {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Let the budget ask `member` (under `id`) for its idle connections.
    pub fn join(&self, id: usize, member: Weak<dyn Reclaim>) {
        let mut m = self.members.lock().unwrap_or_else(|p| p.into_inner());
        m.retain(|(_, w)| w.strong_count() > 0);
        m.push((id, member));
    }

    /// A permit if one is free now.
    pub fn try_take(self: &Arc<Self>) -> Option<Permit> {
        self.open.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < self.max).then_some(n + 1)).ok().map(|_| Permit(self.clone()))
    }

    /// Ask the members other than `asker` to close a connection idle for at least `idle`; `true`
    /// if one did.
    pub fn reclaim(&self, asker: usize, idle: Duration) -> bool {
        self.ask(|id| id != asker, idle)
    }

    fn ask(&self, which: impl Fn(usize) -> bool, idle: Duration) -> bool {
        let members: Vec<_> = self.members.lock().unwrap_or_else(|p| p.into_inner()).iter().filter(|(id, _)| which(*id)).filter_map(|(_, w)| w.upgrade()).collect();
        members.iter().any(|m| m.reclaim_idle(idle))
    }

    /// A permit, waiting up to `wait` for one: meanwhile the other members are asked for their
    /// idle connections, then the asker itself (a pool dialing for a call cannot hand that call
    /// one of its own connections that went idle meanwhile). `None` after `wait`.
    pub async fn take(self: &Arc<Self>, asker: usize, wait: Duration) -> Option<Permit> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if let Some(p) = self.try_take() {
                return Some(p);
            }
            let _ = self.reclaim(asker, Duration::ZERO) || self.ask(|id| id == asker, Duration::ZERO);
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let _ = tokio::time::timeout_at((now + ASK_EVERY).min(deadline), freed).await;
        }
    }
}

/// Drive a dialed connection holding its permit: the permit returns when the connection ends
/// (closed by either side, or the task aborted).
pub fn spawn_counted<F>(conn: F, permit: Option<Permit>) -> tokio::task::JoinHandle<()>
where
    F: std::future::Future + Send + 'static,
{
    tokio::spawn(async move {
        let _permit = permit;
        let _ = conn.await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Idle(AtomicUsize, Mutex<Vec<Permit>>);
    impl Reclaim for Idle {
        fn reclaim_idle(&self, _: Duration) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            self.1.lock().unwrap().pop().is_some()
        }
    }

    #[tokio::test]
    async fn never_more_than_max_and_a_waiter_gets_an_idle_members_connection() {
        let b = ConnBudget::new(3);
        let held: Vec<_> = (0..3).map(|_| b.try_take().unwrap()).collect();
        assert!(b.try_take().is_none());
        assert_eq!(b.open(), 3);
        let idle = Arc::new(Idle(AtomicUsize::new(0), Mutex::new(held)));
        let id = b.id();
        let w: Weak<dyn Reclaim> = Arc::downgrade(&(idle.clone() as Arc<dyn Reclaim>));
        b.join(id, w);
        // the member itself is not asked for its own
        assert!(!b.reclaim(id, Duration::ZERO));
        let p = b.take(b.id(), Duration::from_secs(1)).await.expect("an idle connection given up");
        assert_eq!(b.open(), 3);
        drop(p);
        assert_eq!(b.open(), 2);
        // nothing idle anywhere: a waiter times out
        let all: Vec<_> = std::iter::from_fn(|| b.try_take()).collect();
        assert_eq!(all.len(), 1);
        idle.1.lock().unwrap().clear();
        assert_eq!(b.open(), 1);
        let _more: Vec<_> = std::iter::from_fn(|| b.try_take()).collect();
        assert!(b.take(b.id(), Duration::from_millis(250)).await.is_none());
    }
}
