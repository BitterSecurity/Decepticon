//! The crate's one lock on the process environment for unit tests, which run
//! as threads of one process.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

static LOCK: Mutex<()> = Mutex::new(());

/// Holds the lock and puts every changed variable back when dropped.
pub struct TestEnv {
    saved: Vec<(OsString, Option<OsString>)>,
    _guard: MutexGuard<'static, ()>,
}

impl TestEnv {
    /// Waits for other tests that change or depend on the environment.
    pub fn lock() -> Self {
        Self {
            saved: Vec::new(),
            _guard: LOCK.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    pub fn set(&mut self, name: &str, value: impl AsRef<OsStr>) -> &mut Self {
        self.save(name);
        // SAFETY: the lock is held, and every test that touches the
        // environment takes it.
        unsafe { std::env::set_var(name, value) };
        self
    }

    pub fn unset(&mut self, name: &str) -> &mut Self {
        self.save(name);
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(name) };
        self
    }

    /// Points every home-directory variable at `home`.
    pub fn set_home(&mut self, home: &Path) -> &mut Self {
        self.set("HOME", home).set("USERPROFILE", home)
    }

    fn save(&mut self, name: &str) {
        if !self.saved.iter().any(|(saved, _)| saved == name) {
            self.saved.push((name.into(), std::env::var_os(name)));
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        for (name, value) in self.saved.drain(..) {
            // SAFETY: as in `set`; the guard is released after this body.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// Writes an executable shell script and returns its path.
#[cfg(unix)]
pub fn write_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    // A sibling test may fork while this file is open for writing, and running
    // it would then fail with "text file busy"; a child writes it instead.
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", "printf '%s' \"$2\" > \"$1\"", "sh"])
        .arg(&path)
        .arg(body)
        .status()
        .expect("run /bin/sh");
    assert!(status.success(), "write {}", path.display());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
    path
}
