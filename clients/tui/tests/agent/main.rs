//! The agent hook against a scripted server; ported from `useAgent.test.tsx`.

#[path = "../common/mod.rs"]
mod common;
mod control;
mod delegated;
mod keyboard;
mod mock;
mod requests;
mod saved;
mod sessions;

use std::future::Future;

/// Run a test on one thread with `spawn_local` available.
pub async fn local<T>(test: impl Future<Output = T>) -> T {
    tokio::task::LocalSet::new().run_until(test).await
}
