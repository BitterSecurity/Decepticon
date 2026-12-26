#[cfg(test)]
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex};

use uuid::Uuid;

use super::confined_repo;

type PublishSet = HashSet<(PathBuf, String)>;

static PUBLISHING: LazyLock<(Mutex<PublishSet>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashSet::new()), Condvar::new()));

pub(super) struct PublishGuard {
    key: (PathBuf, String),
}

impl Drop for PublishGuard {
    fn drop(&mut self) {
        let (lock, ready) = &*PUBLISHING;
        lock.lock()
            .expect("reference publish mutex")
            .remove(&self.key);
        ready.notify_all();
    }
}

fn canonical_root(root: &Path) -> Option<PathBuf> {
    root.canonicalize().ok()
}

fn generation_path(root: &Path, slug: &str) -> PathBuf {
    root.join(format!(".{slug}.generation"))
}

pub(super) fn current(root: &Path, slug: &str) -> String {
    let Some(root) = canonical_root(root) else {
        return String::new();
    };
    fs::read_to_string(generation_path(&root, slug))
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

pub(super) fn publish(root: &Path, slug: &str) -> Result<(), String> {
    let root = canonical_root(root).ok_or_else(|| "cannot resolve reference root".to_owned())?;
    let path = generation_path(&root, slug);
    let temporary = root.join(format!(".{slug}.generation-{}", Uuid::new_v4()));
    let token = Uuid::new_v4().to_string();
    let mut file = fs::File::create(&temporary)
        .map_err(|error| format!("cannot write reference generation: {error}"))?;
    file.write_all(token.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("cannot write reference generation: {error}"))?;
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("cannot publish reference generation: {error}")
    })
}

pub(super) fn begin_publish(root: &Path, slug: &str) -> PublishGuard {
    let root = canonical_root(root).unwrap_or_else(|| root.to_path_buf());
    let key = (root, slug.to_owned());
    let (lock, _) = &*PUBLISHING;
    lock.lock()
        .expect("reference publish mutex")
        .insert(key.clone());
    PublishGuard { key }
}

fn publishing(root: &Path, slug: &str) -> bool {
    let Some(root) = canonical_root(root) else {
        return false;
    };
    PUBLISHING
        .0
        .lock()
        .expect("reference publish mutex")
        .contains(&(root, slug.to_owned()))
}

#[cfg(test)]
struct PublishWindowPause {
    arrived: std::sync::Arc<(Mutex<bool>, Condvar)>,
    release: std::sync::Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(test)]
static PUBLISH_WINDOW_PAUSE: LazyLock<Mutex<HashMap<PathBuf, PublishWindowPause>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(super) struct PublishWindowPauseGuard {
    root: PathBuf,
}

#[cfg(test)]
impl Drop for PublishWindowPauseGuard {
    fn drop(&mut self) {
        PUBLISH_WINDOW_PAUSE
            .lock()
            .expect("publish window pause mutex")
            .remove(&self.root);
    }
}

#[cfg(test)]
pub(super) fn install_publish_window_pause(root: &Path) -> PublishWindowPauseGuard {
    let root = root.canonicalize().expect("publish pause root");
    PUBLISH_WINDOW_PAUSE
        .lock()
        .expect("publish window pause mutex")
        .insert(
            root.clone(),
            PublishWindowPause {
                arrived: std::sync::Arc::new((Mutex::new(false), Condvar::new())),
                release: std::sync::Arc::new((Mutex::new(false), Condvar::new())),
            },
        );
    PublishWindowPauseGuard { root }
}

#[cfg(test)]
pub(super) fn wait_for_publish_window_pause(root: &Path) {
    let root = root.canonicalize().expect("publish pause root");
    let arrived = PUBLISH_WINDOW_PAUSE
        .lock()
        .expect("publish window pause mutex")
        .get(&root)
        .expect("publish pause installed")
        .arrived
        .clone();
    let (lock, cv) = &*arrived;
    let mut ready = lock.lock().expect("publish pause arrived");
    while !*ready {
        ready = cv.wait(ready).expect("publish pause arrived wait");
    }
}

#[cfg(test)]
pub(super) fn release_publish_window_pause(root: &Path) {
    let root = root.canonicalize().expect("publish pause root");
    let release = PUBLISH_WINDOW_PAUSE
        .lock()
        .expect("publish window pause mutex")
        .get(&root)
        .expect("publish pause installed")
        .release
        .clone();
    let (lock, cv) = &*release;
    *lock.lock().expect("publish pause release") = true;
    cv.notify_all();
}

#[cfg(test)]
fn pause_publish_window(root: &Path) {
    let Some(root) = root.canonicalize().ok() else {
        return;
    };
    let pause = {
        let guard = PUBLISH_WINDOW_PAUSE
            .lock()
            .expect("publish window pause mutex");
        guard
            .get(&root)
            .map(|pause| (pause.arrived.clone(), pause.release.clone()))
    };
    let Some((arrived, release)) = pause else {
        return;
    };
    let (arrived_lock, arrived_cv) = &*arrived;
    *arrived_lock.lock().expect("publish pause arrived") = true;
    arrived_cv.notify_all();
    let (release_lock, release_cv) = &*release;
    let mut released = release_lock.lock().expect("publish pause release");
    while !*released {
        released = release_cv
            .wait(released)
            .expect("publish pause release wait");
    }
}

#[cfg(not(test))]
fn pause_publish_window(_root: &Path) {}

pub(super) fn wait_until_idle(root: &Path, slug: &str) {
    let Some(canonical) = canonical_root(root) else {
        return;
    };
    let key = (canonical, slug.to_owned());
    let (lock, ready) = &*PUBLISHING;
    let mut publishing = lock.lock().expect("reference publish mutex");
    while publishing.contains(&key) {
        publishing = ready.wait(publishing).expect("reference publish wait");
    }
}

pub(super) fn stable_snapshot<T>(
    root: Option<&Path>,
    slug: &str,
    read: impl Fn(&Path) -> T,
) -> Option<(PathBuf, String, T)> {
    let root = root?;
    loop {
        wait_until_idle(root, slug);
        if fs::symlink_metadata(root.join(slug))
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return None;
        }
        let Some(repo) = confined_repo(Some(root), slug) else {
            if publishing(root, slug) {
                continue;
            }
            return None;
        };
        let generation = current(root, slug);
        let value = read(&repo);
        super::pause_reference_read(Some(root));
        wait_until_idle(root, slug);
        if current(root, slug) == generation
            && confined_repo(Some(root), slug).as_ref() == Some(&repo)
        {
            return Some((repo, generation, value));
        }
    }
}

pub(super) fn copy_checkout(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir(destination)
        .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
    let mut directories = vec![source.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)
            .map_err(|error| format!("cannot stage reference checkout: {error}"))?
        {
            let entry =
                entry.map_err(|error| format!("cannot stage reference checkout: {error}"))?;
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
            let relative = entry
                .path()
                .strip_prefix(source)
                .map_err(|error| format!("cannot stage reference checkout: {error}"))?
                .to_path_buf();
            let target = destination.join(relative);
            if metadata.file_type().is_symlink() {
                #[cfg(unix)]
                {
                    let link = fs::read_link(entry.path())
                        .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
                    std::os::unix::fs::symlink(&link, &target)
                        .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
                }
                #[cfg(not(unix))]
                return Err("reference checkout symlink staging is unsupported".into());
            } else if metadata.is_dir() {
                fs::create_dir(&target)
                    .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
                directories.push(entry.path());
            } else if metadata.is_file() {
                fs::copy(entry.path(), &target)
                    .map_err(|error| format!("cannot stage reference checkout: {error}"))?;
            }
        }
    }
    Ok(())
}

pub(super) fn swap_published(root: &Path, slug: &str, staging: &Path) -> Result<(), String> {
    let published = root.join(slug);
    let retired = root.join(format!(".{slug}-retired-{}", Uuid::new_v4()));
    let _guard = begin_publish(root, slug);
    if published.exists() {
        fs::rename(&published, &retired)
            .map_err(|error| format!("cannot retire published reference: {error}"))?;
        pause_publish_window(root);
    }
    if let Err(error) = fs::rename(staging, &published) {
        if retired.exists() {
            let _ = fs::rename(&retired, &published);
        }
        return Err(format!("cannot install published reference: {error}"));
    }
    publish(root, slug)?;
    if retired.exists() {
        let _ = fs::remove_dir_all(&retired);
    }
    Ok(())
}
