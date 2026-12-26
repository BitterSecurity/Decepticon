//! Custom checkpointers and stores (`quantum-agent.json` `checkpointer.path` / `store.path`).
//!
//! Upstream loads a `BaseCheckpointSaver` / `BaseStore` — an instance, a function returning one,
//! a coroutine or a context manager — from `"<file>:<name>"` and uses it **instead of** the
//! built-in checkpointer / store; the server's own records (assistants, threads, runs, crons)
//! stay in the runtime (memory or Postgres). Here the path is `"<crate dir>:<function>"` and the
//! function returns, synchronously or as a future, any of:
//!
//! - a value implementing [`BaseCheckpointSaver`] (resp. [`BaseStore`]),
//! - an `Arc<dyn BaseCheckpointSaver>` (resp. `Arc<dyn BaseStore>`),
//! - a `Result` of one (`Err` displayed: the server does not start, as upstream's load error).
//!
//! As upstream's, a custom store gets no built-in index or TTL (`store.index` / `store.ttl`
//! configure the built-in store), and checkpoint blob encryption applies to the built-in
//! checkpointers only (a custom saver owns its data format).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use quantum_agent::checkpoint::base::BaseCheckpointSaver;
use quantum_agent::store::base::BaseStore;

/// A loader resolved when the server starts.
pub type Loader<T> = Pin<Box<dyn Future<Output = Result<Arc<T>, String>> + Send>>;

#[doc(hidden)]
pub struct Direct;
#[doc(hidden)]
pub struct Shared;
#[doc(hidden)]
pub struct Fallible<M>(std::marker::PhantomData<M>);
#[doc(hidden)]
pub struct Deferred<M>(std::marker::PhantomData<M>);

/// What a `checkpointer.path` function may return (`M` only tells the forms apart).
pub trait IntoCheckpointer<M> {
    fn into_loader(self) -> Loader<dyn BaseCheckpointSaver>;
}

impl<T: BaseCheckpointSaver> IntoCheckpointer<Direct> for T {
    fn into_loader(self) -> Loader<dyn BaseCheckpointSaver> {
        let a: Arc<dyn BaseCheckpointSaver> = Arc::new(self);
        Box::pin(async move { Ok(a) })
    }
}

impl IntoCheckpointer<Shared> for Arc<dyn BaseCheckpointSaver> {
    fn into_loader(self) -> Loader<dyn BaseCheckpointSaver> {
        Box::pin(async move { Ok(self) })
    }
}

impl<M, T: IntoCheckpointer<M>, E: std::fmt::Display> IntoCheckpointer<Fallible<M>> for Result<T, E> {
    fn into_loader(self) -> Loader<dyn BaseCheckpointSaver> {
        match self {
            Ok(t) => t.into_loader(),
            Err(e) => {
                let e = format!("custom checkpointer failed to load: {e}");
                Box::pin(async move { Err(e) })
            }
        }
    }
}

impl<M, F> IntoCheckpointer<Deferred<M>> for F
where
    F: Future + Send + 'static,
    F::Output: IntoCheckpointer<M>,
{
    fn into_loader(self) -> Loader<dyn BaseCheckpointSaver> {
        Box::pin(async move { self.await.into_loader().await })
    }
}

/// What a `store.path` function may return.
pub trait IntoStore<M> {
    fn into_loader(self) -> Loader<dyn BaseStore>;
}

impl<T: BaseStore> IntoStore<Direct> for T {
    fn into_loader(self) -> Loader<dyn BaseStore> {
        let a: Arc<dyn BaseStore> = Arc::new(self);
        Box::pin(async move { Ok(a) })
    }
}

impl IntoStore<Shared> for Arc<dyn BaseStore> {
    fn into_loader(self) -> Loader<dyn BaseStore> {
        Box::pin(async move { Ok(self) })
    }
}

impl<M, T: IntoStore<M>, E: std::fmt::Display> IntoStore<Fallible<M>> for Result<T, E> {
    fn into_loader(self) -> Loader<dyn BaseStore> {
        match self {
            Ok(t) => t.into_loader(),
            Err(e) => {
                let e = format!("custom store failed to load: {e}");
                Box::pin(async move { Err(e) })
            }
        }
    }
}

impl<M, F> IntoStore<Deferred<M>> for F
where
    F: Future + Send + 'static,
    F::Output: IntoStore<M>,
{
    fn into_loader(self) -> Loader<dyn BaseStore> {
        Box::pin(async move { self.await.into_loader().await })
    }
}
