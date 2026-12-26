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
use std::sync::Mutex;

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

/// Pause a test load after it has read repository files and before it inserts.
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
pub(super) struct ReferenceReadPauseGuard;

#[cfg(test)]
impl Drop for ReferenceReadPauseGuard {
    fn drop(&mut self) {
        clear_reference_read_pause();
    }
}

#[cfg(test)]
pub(super) fn install_reference_read_pause(root: &Path) -> ReferenceReadPauseGuard {
    let root = root.canonicalize().expect("pause root");
    *REFERENCE_READ_PAUSE
        .lock()
        .expect("reference read pause mutex") = Some(ReferenceReadPause {
        root,
        arrived: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
        release: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    });
    ReferenceReadPauseGuard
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
