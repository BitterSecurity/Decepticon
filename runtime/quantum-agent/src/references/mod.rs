//! Local reference catalogs and their agent tools.

pub mod analyst;
pub mod catalog;
mod corpus;
pub mod fetch;
mod generation;
pub mod h1;
pub mod hydrate;
pub mod killchain;
pub mod methodology;
pub mod oneliners;
pub mod payloads;
pub mod poc;

use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::{Mutex, MutexGuard};

use quantum_agent_harness::prelude::ToolRef;

#[cfg(test)]
static REFERENCES_ROOT_ENV: Mutex<()> = Mutex::new(());

#[cfg(test)]
thread_local! {
    static REFERENCES_ROOT_ENV_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn read_default_cache_root() -> Option<PathBuf> {
    std::env::var_os("DECEPTICON_REFERENCES_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".decepticon/references"))
        })
}

fn default_cache_root() -> Option<PathBuf> {
    #[cfg(test)]
    {
        if !REFERENCES_ROOT_ENV_HELD.with(std::cell::Cell::get) {
            let _lock = REFERENCES_ROOT_ENV
                .lock()
                .expect("references root env mutex");
            return read_default_cache_root();
        }
    }
    read_default_cache_root()
}

#[cfg(test)]
pub(super) struct ReferencesRootGuard {
    previous: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ReferencesRootGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe {
                std::env::set_var("DECEPTICON_REFERENCES_ROOT", value);
            },
            None => unsafe {
                std::env::remove_var("DECEPTICON_REFERENCES_ROOT");
            },
        }
        REFERENCES_ROOT_ENV_HELD.with(|held| held.set(false));
    }
}

#[cfg(test)]
pub(super) fn set_references_root(root: &Path) -> ReferencesRootGuard {
    let lock = REFERENCES_ROOT_ENV
        .lock()
        .expect("references root env mutex");
    REFERENCES_ROOT_ENV_HELD.with(|held| held.set(true));
    let previous = std::env::var_os("DECEPTICON_REFERENCES_ROOT");
    unsafe {
        std::env::set_var("DECEPTICON_REFERENCES_ROOT", root);
    }
    ReferencesRootGuard {
        previous,
        _lock: lock,
    }
}

pub(super) fn confined_repo(root: Option<&Path>, slug: &str) -> Option<PathBuf> {
    let root = root.map(Path::to_path_buf).or_else(default_cache_root)?;
    let root = root.canonicalize().ok()?;
    let repo = root.join(slug).canonicalize().ok()?;
    repo.starts_with(&root).then_some(repo)
}

#[cfg(test)]
struct ReferenceReadPause {
    root: PathBuf,
    arrived: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
static REFERENCE_READ_PAUSE: Mutex<Option<ReferenceReadPause>> = Mutex::new(None);
#[cfg(test)]
static REFERENCE_READ_PAUSE_OWNER: Mutex<()> = Mutex::new(());

/// Pause a test load after it has read repository files.
#[cfg(test)]
pub(super) fn pause_reference_read(root: Option<&Path>) {
    let Some(root) = root.and_then(|path| path.canonicalize().ok()) else {
        return;
    };
    let pause = {
        let guard = REFERENCE_READ_PAUSE
            .lock()
            .expect("reference read pause mutex");
        guard.as_ref().and_then(|pause| {
            (pause.root == root).then(|| (pause.arrived.clone(), pause.release.clone()))
        })
    };
    let Some((arrived, release)) = pause else {
        return;
    };
    let (arrived_lock, arrived_cv) = &*arrived;
    *arrived_lock.lock().expect("reference pause arrived") = true;
    arrived_cv.notify_all();
    let (release_lock, release_cv) = &*release;
    let mut released = release_lock.lock().expect("reference pause release");
    while !*released {
        released = release_cv
            .wait(released)
            .expect("reference pause release wait");
    }
}

#[cfg(not(test))]
pub(super) fn pause_reference_read(_root: Option<&Path>) {}

#[cfg(test)]
pub(super) struct ReferenceReadPauseGuard {
    _owner: MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ReferenceReadPauseGuard {
    fn drop(&mut self) {
        clear_reference_read_pause();
    }
}

#[cfg(test)]
pub(super) fn install_reference_read_pause(root: &Path) -> ReferenceReadPauseGuard {
    let owner = REFERENCE_READ_PAUSE_OWNER
        .lock()
        .expect("reference read pause owner");
    let root = root.canonicalize().expect("pause root");
    *REFERENCE_READ_PAUSE
        .lock()
        .expect("reference read pause mutex") = Some(ReferenceReadPause {
        root,
        arrived: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
        release: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    ReferenceReadPauseGuard { _owner: owner }
}

#[cfg(test)]
pub(super) fn wait_for_reference_read_pause() {
    let arrived = REFERENCE_READ_PAUSE
        .lock()
        .expect("reference read pause mutex")
        .as_ref()
        .expect("reference pause installed")
        .arrived
        .clone();
    let (lock, cv) = &*arrived;
    let mut ready = lock.lock().expect("reference pause arrived");
    while !*ready {
        ready = cv.wait(ready).expect("reference pause arrived wait");
    }
}

#[cfg(test)]
pub(super) fn release_reference_read_pause() {
    let release = REFERENCE_READ_PAUSE
        .lock()
        .expect("reference read pause mutex")
        .as_ref()
        .expect("reference pause installed")
        .release
        .clone();
    let (lock, cv) = &*release;
    *lock.lock().expect("reference pause release") = true;
    cv.notify_all();
}

#[cfg(test)]
fn clear_reference_read_pause() {
    *REFERENCE_READ_PAUSE
        .lock()
        .expect("reference read pause mutex") = None;
}

#[cfg(test)]
struct ReferenceInsertPause {
    root: PathBuf,
    arrived: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
static REFERENCE_INSERT_PAUSE: Mutex<Option<ReferenceInsertPause>> = Mutex::new(None);
#[cfg(test)]
static REFERENCE_INSERT_PAUSE_OWNER: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) fn pause_reference_insert(root: Option<&Path>) {
    let Some(root) = root.and_then(|path| path.canonicalize().ok()) else {
        return;
    };
    let pause = {
        let guard = REFERENCE_INSERT_PAUSE
            .lock()
            .expect("reference insert pause mutex");
        guard.as_ref().and_then(|pause| {
            (pause.root == root).then(|| (pause.arrived.clone(), pause.release.clone()))
        })
    };
    let Some((arrived, release)) = pause else {
        return;
    };
    let (arrived_lock, arrived_cv) = &*arrived;
    *arrived_lock.lock().expect("reference insert pause arrived") = true;
    arrived_cv.notify_all();
    let (release_lock, release_cv) = &*release;
    let mut released = release_lock.lock().expect("reference insert pause release");
    while !*released {
        released = release_cv
            .wait(released)
            .expect("reference insert pause release wait");
    }
}

#[cfg(not(test))]
pub(super) fn pause_reference_insert(_root: Option<&Path>) {}

#[cfg(test)]
pub(super) struct ReferenceInsertPauseGuard {
    _owner: MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ReferenceInsertPauseGuard {
    fn drop(&mut self) {
        clear_reference_insert_pause();
    }
}

#[cfg(test)]
pub(super) fn install_reference_insert_pause(root: &Path) -> ReferenceInsertPauseGuard {
    let owner = REFERENCE_INSERT_PAUSE_OWNER
        .lock()
        .expect("reference insert pause owner");
    let root = root.canonicalize().expect("insert pause root");
    *REFERENCE_INSERT_PAUSE
        .lock()
        .expect("reference insert pause mutex") = Some(ReferenceInsertPause {
        root,
        arrived: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
        release: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    ReferenceInsertPauseGuard { _owner: owner }
}

#[cfg(test)]
pub(super) fn wait_for_reference_insert_pause() {
    let arrived = REFERENCE_INSERT_PAUSE
        .lock()
        .expect("reference insert pause mutex")
        .as_ref()
        .expect("reference insert pause installed")
        .arrived
        .clone();
    let (lock, cv) = &*arrived;
    let mut ready = lock.lock().expect("reference insert pause arrived");
    while !*ready {
        ready = cv.wait(ready).expect("reference insert pause arrived wait");
    }
}

#[cfg(test)]
pub(super) fn release_reference_insert_pause() {
    let release = REFERENCE_INSERT_PAUSE
        .lock()
        .expect("reference insert pause mutex")
        .as_ref()
        .expect("reference insert pause installed")
        .release
        .clone();
    let (lock, cv) = &*release;
    *lock.lock().expect("reference insert pause release") = true;
    cv.notify_all();
}

#[cfg(test)]
fn clear_reference_insert_pause() {
    *REFERENCE_INSERT_PAUSE
        .lock()
        .expect("reference insert pause mutex") = None;
}

#[cfg(test)]
struct ReferenceCommitPause {
    root: PathBuf,
    arrived: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
static REFERENCE_COMMIT_PAUSE: Mutex<Option<ReferenceCommitPause>> = Mutex::new(None);
#[cfg(test)]
static REFERENCE_COMMIT_PAUSE_OWNER: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) fn pause_reference_commit(root: Option<&Path>) {
    let Some(root) = root.and_then(|path| path.canonicalize().ok()) else {
        return;
    };
    let pause = {
        let guard = REFERENCE_COMMIT_PAUSE
            .lock()
            .expect("reference commit pause mutex");
        guard.as_ref().and_then(|pause| {
            (pause.root == root).then(|| (pause.arrived.clone(), pause.release.clone()))
        })
    };
    let Some((arrived, release)) = pause else {
        return;
    };
    let (arrived_lock, arrived_cv) = &*arrived;
    *arrived_lock.lock().expect("reference commit pause arrived") = true;
    arrived_cv.notify_all();
    let (release_lock, release_cv) = &*release;
    let mut released = release_lock.lock().expect("reference commit pause release");
    while !*released {
        released = release_cv
            .wait(released)
            .expect("reference commit pause release wait");
    }
}

#[cfg(not(test))]
pub(super) fn pause_reference_commit(_root: Option<&Path>) {}

#[cfg(test)]
struct ReferenceReturnPause {
    root: PathBuf,
    arrived: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
static REFERENCE_RETURN_PAUSE: Mutex<Option<ReferenceReturnPause>> = Mutex::new(None);
#[cfg(test)]
static REFERENCE_RETURN_PAUSE_OWNER: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) fn pause_reference_return(root: Option<&Path>) {
    let Some(root) = root.and_then(|path| path.canonicalize().ok()) else {
        return;
    };
    let pause = {
        let guard = REFERENCE_RETURN_PAUSE
            .lock()
            .expect("reference return pause mutex");
        guard.as_ref().and_then(|pause| {
            (pause.root == root).then(|| (pause.arrived.clone(), pause.release.clone()))
        })
    };
    let Some((arrived, release)) = pause else {
        return;
    };
    let (arrived_lock, arrived_cv) = &*arrived;
    *arrived_lock.lock().expect("reference return pause arrived") = true;
    arrived_cv.notify_all();
    let (release_lock, release_cv) = &*release;
    let mut released = release_lock.lock().expect("reference return pause release");
    while !*released {
        released = release_cv
            .wait(released)
            .expect("reference return pause release wait");
    }
}

#[cfg(not(test))]
pub(super) fn pause_reference_return(_root: Option<&Path>) {}

#[cfg(test)]
pub(super) struct ReferenceReturnPauseGuard {
    _owner: MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ReferenceReturnPauseGuard {
    fn drop(&mut self) {
        *REFERENCE_RETURN_PAUSE
            .lock()
            .expect("reference return pause mutex") = None;
    }
}

#[cfg(test)]
pub(super) fn install_reference_return_pause(root: &Path) -> ReferenceReturnPauseGuard {
    let owner = REFERENCE_RETURN_PAUSE_OWNER
        .lock()
        .expect("reference return pause owner");
    let root = root.canonicalize().expect("return pause root");
    *REFERENCE_RETURN_PAUSE
        .lock()
        .expect("reference return pause mutex") = Some(ReferenceReturnPause {
        root,
        arrived: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
        release: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    ReferenceReturnPauseGuard { _owner: owner }
}

#[cfg(test)]
pub(super) fn wait_for_reference_return_pause() {
    let arrived = REFERENCE_RETURN_PAUSE
        .lock()
        .expect("reference return pause mutex")
        .as_ref()
        .expect("reference return pause installed")
        .arrived
        .clone();
    let (lock, cv) = &*arrived;
    let mut ready = lock.lock().expect("reference return pause arrived");
    while !*ready {
        ready = cv.wait(ready).expect("reference return pause arrived wait");
    }
}

#[cfg(test)]
pub(super) fn release_reference_return_pause() {
    let release = REFERENCE_RETURN_PAUSE
        .lock()
        .expect("reference return pause mutex")
        .as_ref()
        .expect("reference return pause installed")
        .release
        .clone();
    let (lock, cv) = &*release;
    *lock.lock().expect("reference return pause release") = true;
    cv.notify_all();
}

#[cfg(test)]
pub(super) struct ReferenceCommitPauseGuard {
    _owner: MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ReferenceCommitPauseGuard {
    fn drop(&mut self) {
        clear_reference_commit_pause();
    }
}

#[cfg(test)]
pub(super) fn install_reference_commit_pause(root: &Path) -> ReferenceCommitPauseGuard {
    let owner = REFERENCE_COMMIT_PAUSE_OWNER
        .lock()
        .expect("reference commit pause owner");
    let root = root.canonicalize().expect("commit pause root");
    *REFERENCE_COMMIT_PAUSE
        .lock()
        .expect("reference commit pause mutex") = Some(ReferenceCommitPause {
        root,
        arrived: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
        release: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    ReferenceCommitPauseGuard { _owner: owner }
}

#[cfg(test)]
pub(super) fn wait_for_reference_commit_pause() {
    let arrived = REFERENCE_COMMIT_PAUSE
        .lock()
        .expect("reference commit pause mutex")
        .as_ref()
        .expect("reference commit pause installed")
        .arrived
        .clone();
    let (lock, cv) = &*arrived;
    let mut ready = lock.lock().expect("reference commit pause arrived");
    while !*ready {
        ready = cv.wait(ready).expect("reference commit pause arrived wait");
    }
}

#[cfg(test)]
pub(super) fn release_reference_commit_pause() {
    let release = REFERENCE_COMMIT_PAUSE
        .lock()
        .expect("reference commit pause mutex")
        .as_ref()
        .expect("reference commit pause installed")
        .release
        .clone();
    let (lock, cv) = &*release;
    *lock.lock().expect("reference commit pause release") = true;
    cv.notify_all();
}

#[cfg(test)]
fn clear_reference_commit_pause() {
    *REFERENCE_COMMIT_PAUSE
        .lock()
        .expect("reference commit pause mutex") = None;
}

pub(super) fn selected_len(total: usize, limit: i64) -> usize {
    if limit < 0 {
        total.saturating_sub(limit.unsigned_abs().min(usize::MAX as u64) as usize)
    } else {
        total.min(limit as usize)
    }
}

pub fn tools_for_role(role: &str) -> Vec<ToolRef> {
    if role == "analyst" {
        return vec![
            analyst::list_tool(),
            analyst::suggest_tool(),
            analyst::topic_tool(),
            analyst::fetch_tool(),
            analyst::status_tool(),
            analyst::grep_tool(),
            payloads::tool(),
            payloads::classes_tool(),
            poc::tool(),
            h1::tool(),
            oneliners::tool(),
            killchain::tool(),
            killchain::suggest_tool(),
            methodology::tool(),
            analyst::hydrate_tool(),
        ];
    }
    if role == "recon" {
        return vec![oneliners::tool(), killchain::tool()];
    }
    if role == "phisher" {
        return vec![payloads::tool(), methodology::tool(), killchain::tool()];
    }
    if role == "osint_operator" {
        return vec![payloads::tool(), methodology::tool()];
    }
    let mut tools = killchain::tools_for_role(role);
    if role == "exploit" {
        tools.push(poc::tool());
    }
    if matches!(
        role,
        "exploit"
            | "supply_chain_operator"
            | "mobile_operator"
            | "iot_operator"
            | "ics_operator"
            | "forensicator"
            | "wireless_operator"
    ) {
        tools.push(methodology::tool());
    }
    if matches!(
        role,
        "exploit"
            | "supply_chain_operator"
            | "mobile_operator"
            | "iot_operator"
            | "ics_operator"
            | "forensicator"
    ) {
        tools.push(payloads::tool());
    }
    tools
}

#[cfg(test)]
mod pause_owner_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn insert_pause_cannot_replace_an_active_test_owner() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_guard = install_reference_insert_pause(first.path());
        let (ready_send, ready_recv) = mpsc::channel();
        let (installed_send, installed_recv) = mpsc::channel();
        let second_root = second.path().to_path_buf();
        let installer = std::thread::spawn(move || {
            ready_send.send(()).unwrap();
            let _second_guard = install_reference_insert_pause(&second_root);
            installed_send.send(()).unwrap();
        });
        ready_recv.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            installed_recv
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
        assert_eq!(
            REFERENCE_INSERT_PAUSE
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .root,
            first.path().canonicalize().unwrap()
        );
        drop(first_guard);
        installed_recv.recv_timeout(Duration::from_secs(1)).unwrap();
        installer.join().unwrap();
        assert!(REFERENCE_INSERT_PAUSE.lock().unwrap().is_none());
    }
}
